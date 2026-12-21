defmodule Refmd.Sync.ScopeServer do
  @moduledoc """
  Serializes the submissions of one scope and holds its verified view.

  Correctness does not depend on this process being unique across nodes: every
  submission runs in a database transaction that takes an advisory lock on the
  scope and first brings the view up to the scope's last stored position. The
  view is a cache that is rebuilt from the stored objects whenever it may
  differ from them.
  """

  use GenServer, restart: :transient

  alias Refmd.Protocol
  alias Refmd.Sync.{Codec, Events, ObjectType, ScopeStore}
  alias Refmd.Sync.ScopeServer.Storage

  require ObjectType

  @registry Refmd.Sync.Registry
  @supervisor Refmd.Sync.ScopeSupervisor
  @idle_timeout :timer.minutes(10)

  defstruct [
    :kind,
    :id,
    :view,
    :library,
    position: 0,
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
        :ok

      [] ->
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
  end

  @impl true
  def init({kind, id}), do: {:ok, %__MODULE__{kind: kind, id: id}, @idle_timeout}

  @impl true
  def handle_call({:submit, submission, principal, origin_server, opts}, _from, state) do
    {reply, state} =
      Storage.do_submit(state, submission, principal, origin_server, opts, storage_hooks())

    {:reply, reply, state, @idle_timeout}
  end

  def handle_call(:view, _from, state) do
    case ensure_view(state) do
      {:ok, state} -> {:reply, {:ok, state.view}, state, @idle_timeout}
      {:error, reason} -> {:reply, {:error, reason}, %{state | view: nil}, @idle_timeout}
    end
  end

  @impl true
  def handle_info({:account_updated, account}, %{kind: :workspace, view: view} = state)
      when view != nil do
    with {:ok, account_view} <- view(:account, account) do
      Protocol.federated_workspace_view_update_account(view, account_view)
    end

    {:noreply, state, @idle_timeout}
  end

  def handle_info({:account_updated, _}, state), do: {:noreply, state, @idle_timeout}
  def handle_info(:timeout, state), do: {:stop, :normal, state}

  defp storage_hooks do
    %{
      ensure_view: &ensure_view/1,
      reset: &reset/1,
      refresh_accounts: &refresh_accounts/1,
      track_accounts: &track_accounts/2
    }
  end

  defp reset(state), do: %{state | view: nil, position: 0, library: library()}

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

  ## Views

  defp ensure_view(state) do
    last = ScopeStore.current_position(state)
    # A view ahead of the database holds objects that were never stored.
    state =
      if state.view == nil or state.position > last or state.library != library(),
        do: reset(state),
        else: state

    catch_up(state, last)
  end

  # Applies the stored objects after the view's position, rebuilding the view
  # from the start when it has none.
  defp catch_up(%{position: position} = state, last)
       when position >= last and (state.view != nil or state.kind == :workspace) and last > 0,
       do: {:ok, state}

  defp catch_up(%{kind: :workspace} = state, 0), do: {:ok, state}

  defp catch_up(%{kind: :account} = state, last) do
    state =
      if state.view,
        do: state,
        else: %{state | view: Protocol.account_view_new(state.id), position: 0}

    ScopeStore.stored(state, [ObjectType.account_record(), ObjectType.recovery_backup()])
    |> Enum.reduce_while({:ok, state}, fn {position, type, bytes}, {:ok, state} ->
      case Protocol.account_view_apply(state.view, Codec.encode_submission([{type, bytes}])) do
        {:ok, _} -> {:cont, {:ok, %{state | position: position}}}
        {:error, reason} -> {:halt, {:error, reason}}
      end
    end)
    |> finish(last)
  end

  defp catch_up(%{kind: :workspace} = state, last) do
    objects = ScopeStore.stored(state, ObjectType.workspace_state_types())

    state =
      if state.view == nil do
        %{state | accounts: ScopeStore.workspace_account_ids(state.id)}
      else
        new_accounts =
          state.id
          |> ScopeStore.workspace_account_ids(state.position)
          |> MapSet.difference(state.accounts)

        if MapSet.size(new_accounts) > 0 do
          for acct <- ScopeStore.existing_account_scopes(MapSet.to_list(new_accounts)) do
            with {:ok, account_view} when account_view != nil <- view(:account, acct) do
              Protocol.federated_workspace_view_update_account(state.view, account_view)
            end
          end

          %{state | accounts: MapSet.union(state.accounts, new_accounts)}
        else
          state
        end
      end

    state = subscribe_accounts(state, state.accounts)

    objects
    |> Enum.reduce_while({:ok, state}, fn {position, type, bytes}, {:ok, state} ->
      case apply_stored(state, type, bytes) do
        {:ok, state} -> {:cont, {:ok, %{state | position: position}}}
        {:error, reason} -> {:halt, {:error, reason}}
      end
    end)
    |> finish(last)
  end

  defp finish({:ok, state}, last), do: {:ok, %{state | position: max(state.position, last)}}
  defp finish(error, _last), do: error

  defp apply_stored(%{view: nil} = state, type, bytes) do
    account_views =
      state.accounts
      |> Enum.map(&view(:account, &1))
      |> Enum.flat_map(fn
        {:ok, view} -> [view]
        _ -> []
      end)

    case Refmd.Sync.Objects.apply_workspace_object(nil, type, bytes, account_views) do
      {:ok, view} -> {:ok, %{state | view: view}}
      error -> error
    end
  end

  defp apply_stored(state, type, bytes) do
    case Refmd.Sync.Objects.apply_workspace_object(state.view, type, bytes, []) do
      {:ok, view} -> {:ok, %{state | view: view}}
      error -> error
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
