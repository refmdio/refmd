defmodule Refmd.Sync.ScopeServer do
  @moduledoc """
  Serializes the submissions of one scope and holds its verified view.

  Correctness does not depend on this process being unique across nodes: every
  submission runs in a database transaction that takes an advisory lock on the
  scope and first brings the view up to the scope's last stored position. The
  view is a cache backed by binary checkpoints in `scope_checkpoints` and
  rebuilt from stored objects whenever it may differ from them.
  """

  use GenServer, restart: :transient

  alias Refmd.Protocol
  alias Refmd.Sync.{Codec, Events, ObjectType, Objects, ScopeStore}
  alias Refmd.Sync.ScopeServer.Storage

  require ObjectType

  @registry Refmd.Sync.Registry
  @supervisor Refmd.Sync.ScopeSupervisor
  @idle_timeout :timer.minutes(10)
  @checkpoint_dirty_threshold 64

  defstruct [
    :kind,
    :id,
    :view,
    :library,
    position: 0,
    checkpoint_position: 0,
    dirty_state_count: 0,
    accounts: MapSet.new(),
    subscribed: MapSet.new()
  ]

  def start_link({kind, id}) do
    GenServer.start_link(__MODULE__, {kind, id}, name: Events.scope_via(kind, id))
  end

  @doc """
  Submits an encoded `Submission` to a scope on behalf of `principal`, the
  account of the connection.
  """
  @spec submit(:account | :workspace, binary(), binary(), binary() | nil) ::
          {:ok, [non_neg_integer()]} | {:error, map()}
  def submit(kind, id, submission, principal) do
    call(kind, id, {:submit, submission, principal, nil, []})
  end

  @doc """
  Submits an encoded `Submission` received over S2S federation from
  `origin_server`. Skips immediate local attachment chunk presence checks
  (chunks are fetched on demand from peers) and tags stored objects with
  `origin_server` to avoid echo fan-out.
  """
  @spec submit_federated(
          :account | :workspace,
          binary(),
          binary(),
          binary() | nil,
          String.t() | nil,
          keyword()
        ) ::
          {:ok, [non_neg_integer()]} | {:error, map()}
  def submit_federated(kind, id, submission, principal, origin_server, opts \\ []) do
    call(kind, id, {:submit, submission, principal, origin_server, opts})
  end

  @doc "The verified view of a scope."
  def view(kind, id), do: call(kind, id, :view)

  @doc "Stops the scope server for `{kind, id}` if running, dropping its in-memory view."
  def stop(kind, id) do
    case Registry.lookup(@registry, {kind, id}) do
      [{pid, _}] when pid == self() ->
        # Avoid deadlocking by asking the supervisor to terminate ourselves.
        send(pid, :timeout)
        :ok

      [{pid, _}] ->
        DynamicSupervisor.terminate_child(@supervisor, pid)
        await_unregistered(kind, id, pid)
        :ok

      [] ->
        :ok
    end
  end

  defp await_unregistered(kind, id, pid, attempts \\ 50)
  defp await_unregistered(_kind, _id, _pid, 0), do: :ok

  defp await_unregistered(kind, id, pid, attempts) do
    case Registry.lookup(@registry, {kind, id}) do
      [{^pid, _}] ->
        Process.sleep(1)
        await_unregistered(kind, id, pid, attempts - 1)

      _ ->
        :ok
    end
  end

  defp call(kind, id, message) do
    pid =
      case DynamicSupervisor.start_child(@supervisor, {__MODULE__, {kind, id}}) do
        {:ok, pid} -> pid
        {:error, {:already_started, pid}} -> pid
      end

    GenServer.call(pid, message, :timer.minutes(1))
  catch
    :exit, {:noproc, _} -> call(kind, id, message)
    :exit, {:normal, _} -> call(kind, id, message)
    :exit, {:shutdown, _} -> call(kind, id, message)
  end

  @impl true
  def init({kind, id}) do
    Process.flag(:trap_exit, true)
    {:ok, %__MODULE__{kind: kind, id: id}, @idle_timeout}
  end

  @impl true
  def handle_call({:submit, submission, principal, origin_server, opts}, _from, state) do
    {reply, state} =
      Storage.do_submit(state, submission, principal, origin_server, opts, storage_hooks())

    {:reply, reply, state, @idle_timeout}
  end

  def handle_call(:view, _from, state) do
    case ensure_view(state) do
      {:ok, state} -> {:reply, {:ok, state.view}, state, @idle_timeout}
      {:error, reason} -> {:reply, {:error, reason}, reset(state), @idle_timeout}
    end
  end

  @impl true
  def handle_info({:account_updated, account}, %{kind: :workspace, view: view} = state)
      when view != nil do
    state =
      case view(:account, account) do
        {:ok, account_view} when account_view != nil ->
          if Protocol.federated_workspace_view_update_account(view, account_view) do
            %{state | dirty_state_count: state.dirty_state_count + 1}
            |> maybe_checkpoint_inline()
          else
            state
          end

        _ ->
          state
      end

    {:noreply, state, @idle_timeout}
  end

  def handle_info({:account_updated, _}, state), do: {:noreply, state, @idle_timeout}

  def handle_info(:timeout, state) do
    state = flush_checkpoint_safe(state)
    {:stop, :normal, state}
  end

  def handle_info({:EXIT, _from, _reason}, state), do: {:noreply, state, @idle_timeout}

  @impl true
  def terminate(reason, state)
      when reason in [:normal, :shutdown] or
             (is_tuple(reason) and tuple_size(reason) == 2 and elem(reason, 0) == :shutdown) do
    _ = flush_checkpoint_safe(state)
    :ok
  end

  def terminate(_reason, _state), do: :ok

  defp storage_hooks do
    %{
      ensure_view: &ensure_view/1,
      account_view: &view(:account, &1),
      reset: &reset/1,
      refresh_accounts: &refresh_accounts/1,
      track_accounts: &track_accounts/2,
      after_commit: &after_commit/2
    }
  end

  defp reset(state) do
    %{
      state
      | view: nil,
        position: 0,
        checkpoint_position: 0,
        dirty_state_count: 0,
        accounts: MapSet.new(),
        library: library()
    }
  end

  # The loaded build of the native protocol library. Views are resources of
  # the build that made them, so a view made before the development code
  # reloader loaded the library again is rebuilt. The Elixir module can stay
  # the same while the library changes, so development builds compare the
  # library file itself; other builds never reload it.
  @reloadable Application.compile_env(:refmd, :reload_protocol_library, false)

  if @reloadable do
    defp library do
      path = Path.join(:code.priv_dir(:refmd), "native/refmd_nif.so")

      case File.stat(path, time: :posix) do
        {:ok, %{mtime: mtime, size: size}} -> {mtime, size}
        {:error, _} -> nil
      end
    end
  else
    defp library, do: :loaded
  end

  defp refresh_accounts(%{kind: :workspace, view: view} = state) when view != nil do
    for account <- state.accounts do
      with {:ok, account_view} when account_view != nil <- view(:account, account) do
        Protocol.federated_workspace_view_update_account(view, account_view)
      end
    end
  end

  defp refresh_accounts(_state), do: :ok

  ## Views & Binary Checkpoints

  defp ensure_view(state) do
    last = ScopeStore.current_position(state)
    # A view ahead of the database holds objects that were never stored.
    state =
      if state.view == nil or state.position > last or state.library != library(),
        do: reset(state),
        else: state

    catch_up(state, last)
  end

  # Applies the stored objects after the view's position, restoring from a
  # binary checkpoint or rebuilding from the start when it has none.
  defp catch_up(%{position: position} = state, last)
       when position >= last and (state.view != nil or state.kind == :workspace) and last > 0,
       do: {:ok, state}

  defp catch_up(%{kind: :workspace} = state, 0), do: {:ok, state}

  defp catch_up(%{kind: :account, view: nil} = state, 0) do
    {:ok, %{state | view: Protocol.account_view_new(state.id), position: 0}}
  end

  defp catch_up(%{kind: :account, view: nil} = state, last) do
    case try_restore_account_checkpoint(state, last) do
      {:ok, restored_state} -> {:ok, restored_state}
      :fallback -> replay_account_from_scratch(state, last)
    end
  end

  defp catch_up(%{kind: :account} = state, last) do
    rows = ScopeStore.stored(state, account_state_types())

    case apply_account_rows(state, rows) do
      {:ok, state} ->
        state = %{
          state
          | position: max(state.position, last),
            dirty_state_count: state.dirty_state_count + length(rows)
        }

        {:ok, maybe_checkpoint_inline(state)}

      error ->
        error
    end
  end

  defp catch_up(%{kind: :workspace, view: nil} = state, last) do
    case try_restore_workspace_checkpoint(state, last) do
      {:ok, restored_state} -> {:ok, restored_state}
      {:fallback, fallback_state} -> replay_workspace_from_scratch(fallback_state, last)
    end
  end

  defp catch_up(%{kind: :workspace} = state, last) do
    new_accounts =
      state.id
      |> ScopeStore.workspace_account_ids(state.position)
      |> MapSet.difference(state.accounts)

    state =
      if MapSet.size(new_accounts) > 0 do
        # Subscribe BEFORE reading AccountViews so no concurrent account update
        # can slip between reading the view and subscribing to its topic.
        state = subscribe_accounts(state, new_accounts)

        for acct <- ScopeStore.existing_account_scopes(MapSet.to_list(new_accounts)) do
          with {:ok, account_view} when account_view != nil <- view(:account, acct) do
            Protocol.federated_workspace_view_update_account(state.view, account_view)
          end
        end

        %{state | accounts: MapSet.union(state.accounts, new_accounts)}
      else
        state
      end

    delta = ScopeStore.stored(state, ObjectType.workspace_state_types())
    pairs = Enum.map(delta, fn {_pos, type, bytes} -> {type, bytes} end)

    case Protocol.federated_workspace_view_replay_stored(state.view, pairs) do
      :ok ->
        state = %{
          state
          | position: max(state.position, last),
            dirty_state_count: state.dirty_state_count + length(delta)
        }

        {:ok, maybe_checkpoint_inline(state)}

      {:error, reason} ->
        {:error, reason}
    end
  end

  defp try_restore_account_checkpoint(state, last) do
    current_version = Protocol.checkpoint_format_version()

    with %{format_version: ^current_version, position: cp_pos, bytes: bytes}
         when cp_pos > 0 and cp_pos <= last <- ScopeStore.load_checkpoint(:account, state.id),
         {:ok, view} <- Protocol.account_view_from_checkpoint(state.id, bytes) do
      base = %{
        state
        | view: view,
          position: cp_pos,
          checkpoint_position: cp_pos,
          dirty_state_count: 0
      }

      delta = ScopeStore.stored(base, account_state_types())

      case apply_account_rows(base, delta) do
        {:ok, caught_up} ->
          caught_up = %{caught_up | position: max(caught_up.position, last)}

          caught_up =
            cond do
              delta != [] -> persist_checkpoint_safe(caught_up)
              last > cp_pos -> advance_or_persist_checkpoint_safe(caught_up)
              true -> caught_up
            end

          {:ok, caught_up}

        {:error, _} ->
          :fallback
      end
    else
      _ -> :fallback
    end
  end

  defp replay_account_from_scratch(state, last) do
    fresh = %{
      state
      | view: Protocol.account_view_new(state.id),
        position: 0,
        checkpoint_position: 0,
        dirty_state_count: 0
    }

    rows = ScopeStore.stored(fresh, account_state_types())

    case apply_account_rows(fresh, rows) do
      {:ok, caught_up} ->
        caught_up = %{caught_up | position: max(caught_up.position, last)}
        caught_up = if last > 0, do: persist_checkpoint_safe(caught_up), else: caught_up
        {:ok, caught_up}

      error ->
        error
    end
  end

  defp apply_account_rows(state, rows) do
    Enum.reduce_while(rows, {:ok, state}, fn {position, type, bytes}, {:ok, acc} ->
      case Protocol.account_view_apply(acc.view, Codec.encode_submission([{type, bytes}])) do
        {:ok, _} -> {:cont, {:ok, %{acc | position: position}}}
        {:error, reason} -> {:halt, {:error, reason}}
      end
    end)
  end

  defp try_restore_workspace_checkpoint(state, last) do
    current_version = Protocol.checkpoint_format_version()

    case ScopeStore.load_checkpoint(:workspace, state.id) do
      %{
        format_version: ^current_version,
        position: cp_pos,
        account_ids: cp_account_ids,
        bytes: bytes
      }
      when cp_pos > 0 and cp_pos <= last ->
        accounts =
          cp_account_ids
          |> MapSet.new()
          |> MapSet.union(ScopeStore.workspace_account_ids(state.id, cp_pos))

        # Subscribe to account log topics BEFORE reading AccountViews to prevent
        # any race window with concurrent account revocations/rotations.
        state = subscribe_accounts(%{state | accounts: accounts}, accounts)
        account_views = load_existing_account_views(accounts)

        with {:ok, view} <-
               Protocol.federated_workspace_view_from_checkpoint(state.id, bytes, account_views) do
          delta =
            ScopeStore.stored(%{state | position: cp_pos}, ObjectType.workspace_state_types())

          pairs = Enum.map(delta, fn {_pos, type, obj_bytes} -> {type, obj_bytes} end)

          case Protocol.federated_workspace_view_replay_stored(view, pairs) do
            :ok ->
              restored = %{
                state
                | view: view,
                  position: last,
                  checkpoint_position: cp_pos,
                  dirty_state_count: length(delta)
              }

              restored =
                cond do
                  delta != [] -> persist_checkpoint_safe(restored)
                  last > cp_pos -> advance_or_persist_checkpoint_safe(restored)
                  true -> restored
                end

              {:ok, restored}

            {:error, _} ->
              {:fallback, %{state | accounts: MapSet.new()}}
          end
        else
          _ -> {:fallback, %{state | accounts: MapSet.new()}}
        end

      _ ->
        {:fallback, state}
    end
  end

  defp replay_workspace_from_scratch(state, last) do
    accounts = ScopeStore.workspace_account_ids(state.id, 0)

    # Subscribe BEFORE reading AccountViews so no concurrent account update is missed.
    state =
      %{
        state
        | view: nil,
          position: 0,
          checkpoint_position: 0,
          dirty_state_count: 0,
          accounts: accounts
      }
      |> subscribe_accounts(accounts)

    case ScopeStore.stored(state, ObjectType.workspace_state_types()) do
      [] ->
        {:ok, %{state | position: last}}

      [{_first_pos, first_type, first_bytes} | rest] ->
        account_views = load_existing_account_views(accounts)

        with {:ok, view} <-
               Objects.apply_workspace_object(nil, first_type, first_bytes, account_views),
             pairs = Enum.map(rest, fn {_pos, type, bytes} -> {type, bytes} end),
             :ok <- Protocol.federated_workspace_view_replay_stored(view, pairs) do
          replayed = %{
            state
            | view: view,
              position: last,
              dirty_state_count: 1 + length(rest)
          }

          {:ok, persist_checkpoint_safe(replayed)}
        else
          {:error, reason} -> {:error, reason}
        end
    end
  end

  defp load_existing_account_views(accounts) do
    accounts
    |> MapSet.to_list()
    |> ScopeStore.existing_account_scopes()
    |> Enum.flat_map(fn acct ->
      case view(:account, acct) do
        {:ok, v} when v != nil -> [v]
        _ -> []
      end
    end)
  end

  defp account_state_types, do: [ObjectType.account_record(), ObjectType.recovery_backup()]

  defp after_commit(state, objects) do
    mutations = count_state_mutations(state.kind, objects)

    if mutations > 0 do
      %{state | dirty_state_count: state.dirty_state_count + mutations}
      |> maybe_checkpoint_inline()
    else
      state
    end
  end

  defp count_state_mutations(:account, objects) do
    state_types = account_state_types()
    Enum.count(objects, fn {type, _} -> type in state_types end)
  end

  defp count_state_mutations(:workspace, objects) do
    state_types = ObjectType.workspace_state_types()
    Enum.count(objects, fn {type, _} -> type in state_types end)
  end

  defp maybe_checkpoint_inline(%{dirty_state_count: dirty} = state)
       when dirty >= @checkpoint_dirty_threshold do
    persist_checkpoint_safe(state)
  end

  defp maybe_checkpoint_inline(state), do: state

  defp persist_checkpoint_safe(state) do
    persist_checkpoint(state)
  rescue
    _ -> state
  catch
    _, _ -> state
  end

  defp advance_or_persist_checkpoint_safe(state) do
    advance_or_persist_checkpoint(state)
  rescue
    _ -> state
  catch
    _, _ -> state
  end

  defp flush_checkpoint_safe(state) do
    flush_checkpoint(state)
  rescue
    _ -> state
  catch
    _, _ -> state
  end

  defp persist_checkpoint(%{view: nil} = state), do: state
  defp persist_checkpoint(%{position: pos} = state) when pos <= 0, do: state

  defp persist_checkpoint(%{kind: :account, id: id, view: view, position: pos} = state) do
    bytes = Protocol.account_view_to_checkpoint(view)
    ScopeStore.put_checkpoint(:account, id, pos, [], bytes)
    %{state | checkpoint_position: pos, dirty_state_count: 0}
  end

  defp persist_checkpoint(
         %{kind: :workspace, id: id, view: view, position: pos, accounts: accounts} = state
       ) do
    bytes = Protocol.federated_workspace_view_to_checkpoint(view)
    account_ids = accounts |> MapSet.to_list() |> Enum.sort()
    ScopeStore.put_checkpoint(:workspace, id, pos, account_ids, bytes)
    %{state | checkpoint_position: pos, dirty_state_count: 0}
  end

  defp advance_or_persist_checkpoint(%{view: nil} = state), do: state
  defp advance_or_persist_checkpoint(%{position: pos} = state) when pos <= 0, do: state

  defp advance_or_persist_checkpoint(%{checkpoint_position: cp_pos} = state) when cp_pos <= 0 do
    persist_checkpoint(state)
  end

  defp advance_or_persist_checkpoint(state) do
    case ScopeStore.advance_checkpoint_position(
           state.kind,
           state.id,
           state.position,
           state.checkpoint_position
         ) do
      :ok -> %{state | checkpoint_position: state.position, dirty_state_count: 0}
      :missing -> persist_checkpoint(state)
    end
  end

  defp flush_checkpoint(%{view: nil} = state), do: state
  defp flush_checkpoint(%{position: pos} = state) when pos <= 0, do: state

  defp flush_checkpoint(state) do
    cond do
      state.checkpoint_position == 0 or state.dirty_state_count > 0 ->
        persist_checkpoint(state)

      state.position > state.checkpoint_position ->
        advance_or_persist_checkpoint(state)

      true ->
        state
    end
  end

  ## Notifications

  defp subscribe_accounts(state, accounts) do
    new = MapSet.difference(accounts, state.subscribed)

    Enum.each(
      new,
      &Phoenix.PubSub.subscribe(Refmd.PubSub, Events.account_log_topic(&1))
    )

    %{state | subscribed: MapSet.union(state.subscribed, new)}
  end

  defp track_accounts(%{kind: :workspace} = state, admitted) do
    seen =
      admitted
      |> Enum.flat_map(& &1.accounts)
      |> MapSet.new()

    state
    |> subscribe_accounts(seen)
    |> Map.update!(:accounts, &MapSet.union(&1, seen))
  end

  defp track_accounts(state, _admitted), do: state
end
