defmodule Refmd.Sync.Scopes do
  @moduledoc """
  Starts and finds the `Refmd.Sync.ScopeServer` of each account and workspace.
  """

  use Supervisor

  alias Refmd.Sync.ScopeServer

  @registry Refmd.Sync.Registry
  @supervisor Refmd.Sync.ScopeSupervisor

  def start_link(_), do: Supervisor.start_link(__MODULE__, [], name: __MODULE__)

  @impl true
  def init(_) do
    children = [
      {Registry, keys: :unique, name: @registry},
      {DynamicSupervisor, name: @supervisor, strategy: :one_for_one}
    ]

    Supervisor.init(children, strategy: :one_for_all)
  end

  @doc false
  def via(kind, id), do: {:via, Registry, {@registry, {kind, id}}}

  @doc "The PubSub topic on which a scope announces stored objects."
  def topic(kind, id), do: "scope:#{kind}:" <> Base.url_encode64(id, padding: false)

  @doc """
  Submits an encoded `Submission` to a scope on behalf of `principal`, the
  account of the connection. Returns the positions of the stored objects, or a
  rejection with its `reason`, `index`, and `sequence`.
  """
  @spec submit(:account | :workspace, binary(), binary(), binary()) ::
          {:ok, [non_neg_integer()]} | {:error, map()}
  def submit(kind, id, submission, principal) do
    call(kind, id, {:submit, submission, principal})
  end

  @doc "The verified view of a scope."
  def view(kind, id), do: call(kind, id, :view)

  @doc "Stops the scope server for `{kind, id}` if running, dropping its in-memory view."
  def stop(kind, id) do
    case Registry.lookup(@registry, {kind, id}) do
      [{pid, _}] ->
        DynamicSupervisor.terminate_child(@supervisor, pid)
        :ok

      [] ->
        :ok
    end
  end

  defp call(kind, id, message) do
    pid =
      case DynamicSupervisor.start_child(@supervisor, {ScopeServer, {kind, id}}) do
        {:ok, pid} -> pid
        {:error, {:already_started, pid}} -> pid
      end

    GenServer.call(pid, message, :timer.minutes(1))
  catch
    :exit, {:noproc, _} -> call(kind, id, message)
    :exit, {:normal, _} -> call(kind, id, message)
  end
end
