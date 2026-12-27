defmodule Refmd.Federation.Sync.Peers do
  @moduledoc """
  Workspace federation peer membership tracking, S2S peer ACL checks, and
  triggering asynchronous cleanup when the last local member leaves.
  """

  import Ecto.Query

  alias Refmd.Federation.{Accounts, Config, State}
  alias Refmd.Federation.Sync.RemovalProofs
  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.Scopes

  @day_ms 24 * 60 * 60 * 1000

  @doc "Deletes all federation peer records and cached peer entries for a purged workspace."
  @spec delete_workspace(binary()) :: :ok
  def delete_workspace(workspace) when is_binary(workspace) do
    from(p in "workspace_federation_peers", where: p.workspace == ^workspace)
    |> Repo.delete_all()

    State.invalidate_cached_peers(workspace)
    :ok
  end

  @doc "Purges expired federation proofs, pending invites, S2S nonces, and stale outbox rows."
  @spec delete_expired_records(DateTime.t()) :: :ok
  def delete_expired_records(%DateTime{} = now) do
    from(p in "removed_workspace_proofs", where: p.expires_at < ^now) |> Repo.delete_all()

    from(i in "federated_invites", where: i.expires_at < ^now and i.status == "pending")
    |> Repo.delete_all()

    from(n in "federation_s2s_nonces", where: n.expires_at < ^now) |> Repo.delete_all()

    outbox_cutoff = DateTime.add(now, -7 * @day_ms, :millisecond)
    from(o in "federation_outbox", where: o.inserted_at < ^outbox_cutoff) |> Repo.delete_all()
    :ok
  end

  @doc """
  Checks whether `origin_server` is currently an authorized participating peer
  of `workspace`. Servers with zero active members are rejected (`false`).
  """
  @spec authorized_peer?(binary(), String.t()) :: boolean()
  def authorized_peer?(<<_::128>> = workspace, origin_server) when is_binary(origin_server) do
    origin = String.downcase(String.trim(origin_server))

    # Fast-reject nonexistent workspaces via PK lookup before calling `Scopes.view`
    # so uninvited peers cannot spawn zombie idle `ScopeServer` processes.
    if not Repo.exists?(
         from(s in "scopes",
           where: s.kind == "workspace" and s.scope_id == ^workspace and s.last_position > 0,
           select: 1,
           limit: 1
         )
       ) do
      false
    else
      case Scopes.view(:workspace, workspace) do
        {:ok, view} when view != nil ->
          state = Protocol.federated_workspace_view_state(view)
          servers = Protocol.federated_workspace_view_participating_servers(view)

          cond do
            state.deleted ->
              false

            origin in servers ->
              true

            true ->
              member_ids = Enum.map(state.members, &elem(&1, 0))
              remote_member_ids = Enum.reject(member_ids, &Accounts.local_account?/1)

              remote_member_ids != [] and
                from(r in "remote_accounts",
                  where: r.account_id in ^remote_member_ids and r.home_server == ^origin,
                  select: 1,
                  limit: 1
                )
                |> Repo.exists?()
          end

        _ ->
          false
      end
    end
  end

  def authorized_peer?(_, _), do: false

  @doc """
  Returns true while a local invitee holds any unexpired `pending` federated
  invite for `workspace` (from an allowed inviter server) and `origin_server`
  is an allowed peer, indicating a Stage-2 join may be in flight before
  `import_join_state` completes (including 3-server workspaces where another
  existing peer fans out objects before the joiner finishes importing state).
  """
  @spec pending_join?(binary(), String.t()) :: boolean()
  def pending_join?(<<_::128>> = workspace, origin_server) when is_binary(origin_server) do
    origin = String.downcase(String.trim(origin_server))

    if Config.peer_allowed?(origin) do
      now = DateTime.utc_now()

      from(i in "federated_invites",
        where: i.workspace == ^workspace and i.status == "pending" and i.expires_at > ^now,
        distinct: true,
        select: i.inviter_server
      )
      |> Repo.all()
      |> Enum.any?(&Config.peer_allowed?/1)
    else
      false
    end
  end

  @doc "Registers `server_name` as a participating peer of `workspace`."
  @spec register_peer(binary(), String.t()) :: :ok
  def register_peer(<<_::128>> = workspace, server_name) when is_binary(server_name) do
    server = String.downcase(String.trim(server_name))

    if server != Config.server_name() and Protocol.validate_server_name(server) do
      now = DateTime.utc_now()

      Repo.insert_all(
        "workspace_federation_peers",
        [
          %{
            workspace: workspace,
            server_name: server,
            last_synced_position: 0,
            last_seen_at: now,
            inserted_at: now,
            updated_at: now
          }
        ],
        on_conflict: {:replace, [:last_seen_at, :updated_at]},
        conflict_target: [:workspace, :server_name]
      )

      Refmd.Federation.State.invalidate_cached_peers(workspace)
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
  asynchronous cleanup under `TaskSupervisor`.
  """
  @spec reconcile_peers_and_leave(binary(), term(), keyword()) :: :ok
  def reconcile_peers_and_leave(<<_::128>> = workspace, view, opts \\ [])
      when view != nil do
    state = Protocol.federated_workspace_view_state(view)
    member_ids = Enum.map(state.members, &elem(&1, 0))
    remote_member_ids = Enum.reject(member_ids, &Accounts.local_account?/1)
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

    Enum.each(active_remote_peers, &register_peer(workspace, &1))

    if active_remote_peers == [] do
      from(p in "workspace_federation_peers", where: p.workspace == ^workspace)
      |> Repo.delete_all()
    else
      from(p in "workspace_federation_peers",
        where: p.workspace == ^workspace and p.server_name not in ^active_remote_peers
      )
      |> Repo.delete_all()
    end

    Refmd.Federation.State.invalidate_cached_peers(workspace)

    local_member_exists? =
      member_ids != [] and
        from(u in Refmd.Accounts.User,
          where: u.account_id in ^member_ids and is_nil(u.disabled_at),
          select: 1,
          limit: 1
        )
        |> Repo.exists?()

    if not Keyword.get(opts, :importing, false) and not local_member_exists? and not state.deleted and
         active_remote_peers != [] do
      Task.Supervisor.start_child(Refmd.Federation.TaskSupervisor, fn ->
        RemovalProofs.handle_last_local_member_left(workspace)
      end)
    end

    :ok
  end
end
