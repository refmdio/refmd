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
  alias Refmd.Sync.{Events, ScopeStore}
  alias Refmd.Sync.ScopeServer.{Checkpoint, Storage}

  @registry Refmd.Sync.Registry
  @supervisor Refmd.Sync.ScopeSupervisor
  @idle_timeout :timer.minutes(10)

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
  def submit(:workspace, id, submission, principal) do
    # Verify attachment chunk presence in the caller process so large (up to
    # 100 MiB) chunk reads and hashing never block ScopeServer for other editors.
    with {:ok, objects} <- Refmd.Sync.Codec.decode_submission(submission),
         :not_found <- ScopeStore.existing_positions(%{kind: :workspace, id: id}, objects) do
      case ScopeStore.attachments_present(%{kind: :workspace, id: id}, objects, nil) do
        :ok ->
          call(
            :workspace,
            id,
            {:submit, submission, principal, nil, [attachments_verified: true]}
          )

        {:error, _} = error ->
          error
      end
    else
      {:existing, positions} -> {:ok, positions}
      _ -> call(:workspace, id, {:submit, submission, principal, nil, []})
    end
  end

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
            |> Checkpoint.maybe_checkpoint_inline()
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
    state = Checkpoint.flush_checkpoint_safe(state)
    {:stop, :normal, state}
  end

  def handle_info({:EXIT, _from, _reason}, state), do: {:noreply, state, @idle_timeout}

  @impl true
  def terminate(reason, state)
      when reason in [:normal, :shutdown] or
             (is_tuple(reason) and tuple_size(reason) == 2 and elem(reason, 0) == :shutdown) do
    _ = Checkpoint.flush_checkpoint_safe(state)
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
      after_commit: &Checkpoint.after_commit/2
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

  defp ensure_view(state) do
    last = ScopeStore.current_position(state)
    # A view ahead of the database holds objects that were never stored.
    state =
      if state.view == nil or state.position > last or state.library != library(),
        do: reset(state),
        else: state

    Checkpoint.catch_up(state, last, &subscribe_accounts/2, &view(:account, &1))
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
