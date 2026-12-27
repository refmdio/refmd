defmodule Refmd.Sync.Memberships do
  @moduledoc """
  The workspaces an account is a member of (`docs/sync.md`, section 4.2).

  Candidates are the workspaces whose authorization entries name the account;
  each is confirmed against the workspace's latest verified state.
  """

  import Ecto.Query

  alias Refmd.Protocol
  alias Refmd.Repo
  alias Refmd.Sync.{Events, Scopes}

  @manage_members 9

  defdelegate owners_from_members(members), to: Events
  defdelegate account_log_topic(account_id), to: Events
  defdelegate topic(account), to: Events, as: :memberships_topic

  @doc "The workspaces whose latest state has `account` as a member."
  @spec list(binary()) :: [binary()]
  def list(account) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.object_type in [16, 32],
      where: fragment("? @> ?", o.account_ids, type(^[account], {:array, :binary})),
      distinct: true,
      select: o.scope_id
    )
    |> Repo.all()
    |> Enum.filter(&member?(&1, account))
  end

  @doc "Whether the latest state of `workspace` has `account` as a member."
  @spec member?(binary(), binary()) :: boolean()
  def member?(workspace, account) do
    MapSet.member?(member_set(workspace), account)
  end

  @doc "The `MapSet` of active members of `workspace` in its latest state."
  @spec member_set(binary()) :: MapSet.t(binary())
  def member_set(workspace) do
    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        state = Protocol.federated_workspace_view_state(view)

        if state.deleted do
          MapSet.new()
        else
          MapSet.new(state.members, fn {member, _role, _permissions} -> member end)
        end

      _ ->
        MapSet.new()
    end
  end

  @doc "The active owners of `workspace`, in its latest state."
  @spec owners(binary()) :: [binary()]
  def owners(workspace) do
    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        case Protocol.federated_workspace_view_state(view) do
          %{deleted: false, members: members} ->
            owners_from_members(members)

          _ ->
            []
        end

      _ ->
        []
    end
  end

  @doc "The members of `workspace` that may add members, in its latest state."
  @spec managers(binary()) :: [binary()]
  def managers(workspace) do
    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        case Protocol.federated_workspace_view_state(view) do
          %{deleted: false, members: members} ->
            for {member, _role, permissions} <- members,
                Bitwise.band(permissions, Bitwise.bsl(1, @manage_members)) != 0,
                do: member

          _ ->
            []
        end

      _ ->
        []
    end
  end

  @doc "Whether `account` may add members to `workspace` in its latest state."
  @spec manager?(binary(), binary()) :: boolean()
  def manager?(workspace, account), do: account in managers(workspace)
end
