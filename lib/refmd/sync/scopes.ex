defmodule Refmd.Sync.Scopes do
  @moduledoc """
  Supervises the registry and dynamic supervisor of `Refmd.Sync.ScopeServer`
  processes and delegates scope operations.
  """

  use Supervisor

  alias Refmd.Protocol
  alias Refmd.Sync.{Events, ObjectType, ScopeServer}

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

  @doc "Whether delivering `rows` for `kind` requires a client with the `dag_v2` capability."
  @spec requires_v2_upgrade?(boolean(), atom(), [map()]) :: boolean()
  def requires_v2_upgrade?(false, :workspace, rows) do
    v2_types = ObjectType.v2_workspace_types()
    Enum.any?(rows, fn row -> row.object_type in v2_types end)
  end

  def requires_v2_upgrade?(_dag_v2?, _kind, _rows), do: false

  @doc """
  Prevents v1-only clients from joining a v2 DAG workspace and corrupting their
  local cursor via lossy decoding.
  """
  @spec check_v2_capability(binary(), boolean()) :: :ok | {:error, :upgrade_required}
  def check_v2_capability(workspace, dag_v2?) when is_boolean(dag_v2?) do
    case view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        if Protocol.federated_workspace_view_state(view).is_v2 and not dag_v2? do
          {:error, :upgrade_required}
        else
          :ok
        end

      _ ->
        :ok
    end
  end
end
