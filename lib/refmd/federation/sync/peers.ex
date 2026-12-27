defmodule Refmd.Federation.Sync.Peers do
  @moduledoc """
  Workspace federation peer ACL checks and delegation to
  `Refmd.Federation.PeerStore` / `Refmd.Federation.State`.
  """

  import Ecto.Query

  alias Refmd.Accounts
  alias Refmd.Federation.{Config, PeerStore, State}
  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.Scopes

  defdelegate delete_workspace(workspace), to: PeerStore
  defdelegate register_peer(workspace, server_name), to: PeerStore
  defdelegate register_peers(workspace, server_names), to: PeerStore
  defdelegate list_peers(workspace), to: PeerStore
  defdelegate reconcile_peers_and_leave(workspace, view, opts \\ []), to: PeerStore
  defdelegate delete_expired_records(now), to: State

  @doc """
  Checks whether `origin_server` is currently an authorized participating peer
  of `workspace`. Servers with zero active members are rejected (`false`).
  """
  @spec authorized_peer?(binary(), String.t()) :: boolean()
  def authorized_peer?(<<_::128>> = workspace, origin_server) when is_binary(origin_server) do
    origin = String.downcase(String.trim(origin_server))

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
              local_ids = Accounts.local_account_ids(member_ids)
              remote_member_ids = Enum.reject(member_ids, &MapSet.member?(local_ids, &1))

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
  is an allowed peer.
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
end
