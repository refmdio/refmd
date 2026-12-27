defmodule Refmd.Federation.PeerStore do
  @moduledoc """
  Workspace federation peer table persistence (`workspace_federation_peers`)
  and post-commit peer list reconciliation against an already-loaded
  `FederatedWorkspaceView`.
  """

  import Ecto.Query

  alias Refmd.Accounts
  alias Refmd.Federation.{Config, State}
  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.MaintenanceQueue

  @doc "Deletes all federation peer records and cached peer entries for a purged workspace."
  @spec delete_workspace(binary()) :: :ok
  def delete_workspace(workspace) when is_binary(workspace) do
    from(p in "workspace_federation_peers", where: p.workspace == ^workspace)
    |> Repo.delete_all()

    State.invalidate_cached_peers(workspace)
    :ok
  end

  @doc "Registers `server_name` as a participating peer of `workspace`."
  @spec register_peer(binary(), String.t()) :: :ok
  def register_peer(<<_::128>> = workspace, server_name) when is_binary(server_name) do
    register_peers(workspace, [server_name])
  end

  @doc "Batch-registers multiple participating peer server names for `workspace` in one upsert."
  @spec register_peers(binary(), [String.t()]) :: :ok
  def register_peers(<<_::128>> = workspace, server_names) when is_list(server_names) do
    self_server = Config.server_name()

    valid_servers =
      server_names
      |> Enum.filter(&is_binary/1)
      |> Enum.map(&String.downcase(String.trim(&1)))
      |> Enum.filter(&(&1 != self_server and Protocol.validate_server_name(&1)))
      |> Enum.uniq()

    if valid_servers != [] do
      now = DateTime.utc_now()

      rows =
        Enum.map(valid_servers, fn server ->
          %{
            workspace: workspace,
            server_name: server,
            last_synced_position: 0,
            last_seen_at: now,
            inserted_at: now,
            updated_at: now
          }
        end)

      Repo.insert_all(
        "workspace_federation_peers",
        rows,
        on_conflict: {:replace, [:last_seen_at, :updated_at]},
        conflict_target: [:workspace, :server_name]
      )

      State.invalidate_cached_peers(workspace)
    end

    :ok
  end

  @doc "Lists remote peer server names currently tracked for `workspace`."
  @spec list_peers(binary()) :: [String.t()]
  def list_peers(<<_::128>> = workspace) do
    from(p in "workspace_federation_peers",
      where: p.workspace == ^workspace,
      select: p.server_name
    )
    |> Repo.all()
  end

  @doc """
  Reconciles `workspace_federation_peers` against the resolved `view` after a
  membership/authorization change. When zero local members remain, schedules
  asynchronous cleanup on Oban's `:maintenance` queue.
  """
  @spec reconcile_peers_and_leave(binary(), term(), keyword()) :: :ok
  def reconcile_peers_and_leave(<<_::128>> = workspace, view, opts \\ [])
      when view != nil do
    state = Protocol.federated_workspace_view_state(view)
    member_ids = Enum.map(state.members, &elem(&1, 0))
    local_ids = Accounts.local_account_ids(member_ids)
    remote_member_ids = Enum.reject(member_ids, &MapSet.member?(local_ids, &1))
    self_server = Config.server_name()

    from_view = Protocol.federated_workspace_view_participating_servers(view)

    from_cache =
      if remote_member_ids == [] do
        []
      else
        from(r in "remote_accounts",
          where: r.account_id in ^remote_member_ids,
          distinct: true,
          select: r.home_server
        )
        |> Repo.all()
      end

    active_remote_peers =
      (from_view ++ from_cache)
      |> Enum.map(&String.downcase/1)
      |> Enum.reject(&(&1 == self_server or not Protocol.validate_server_name(&1)))
      |> Enum.uniq()

    register_peers(workspace, active_remote_peers)

    if active_remote_peers == [] do
      from(p in "workspace_federation_peers", where: p.workspace == ^workspace)
      |> Repo.delete_all()
    else
      from(p in "workspace_federation_peers",
        where: p.workspace == ^workspace and p.server_name not in ^active_remote_peers
      )
      |> Repo.delete_all()
    end

    State.invalidate_cached_peers(workspace)

    local_member_exists? =
      member_ids != [] and
        from(u in Accounts.User,
          where: u.account_id in ^member_ids and is_nil(u.disabled_at),
          select: 1,
          limit: 1
        )
        |> Repo.exists?()

    if not Keyword.get(opts, :importing, false) and not local_member_exists? and not state.deleted and
         active_remote_peers != [] do
      MaintenanceQueue.schedule_last_local_member_left(workspace)
    end

    :ok
  end
end
