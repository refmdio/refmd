defmodule Refmd.Sync.Scopes do
  @moduledoc """
  Supervises the registry and dynamic supervisor of `Refmd.Sync.ScopeServer`
  processes and delegates scope operations.
  """

  use Supervisor

  alias Refmd.Sync.{Events, ScopeServer}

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
  defdelegate via(kind, id), to: Events, as: :scope_via
  defdelegate topic(kind, id), to: Events, as: :scope_topic
  defdelegate submit(kind, id, submission, principal), to: ScopeServer
  defdelegate submit_federated(kind, id, submission, principal, origin_server), to: ScopeServer

  defdelegate submit_federated(kind, id, submission, principal, origin_server, opts),
    to: ScopeServer

  defdelegate view(kind, id), to: ScopeServer
  defdelegate stop(kind, id), to: ScopeServer
end
