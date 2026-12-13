defmodule Refmd.Sync.Memberships do
  @moduledoc """
  The workspaces an account is a member of (`docs/sync.md`, section 4.2).

  Candidates are the workspaces whose authorization entries name the account;
  each is confirmed against the workspace's latest verified state.
  """

  import Ecto.Query

  alias Refmd.Protocol
  alias Refmd.Repo
  alias Refmd.Sync.{ObjectType, Scopes}

  require ObjectType

  @manage_members 9
  @owner_role <<0::128>>

  @doc "The built-in Owner role identifier."
  @spec owner_role() :: binary()
  def owner_role, do: @owner_role

  @doc "Extracts owner account IDs from a workspace view's `members` list."
  @spec owners_from_members([{binary(), binary(), integer()}]) :: [binary()]
  def owners_from_members(members) do
    for {member, @owner_role, _permissions} <- members, do: member
  end

  @doc "The PubSub topic on which account log updates are announced."
  @spec account_log_topic(binary()) :: String.t()
  def account_log_topic(account_id), do: "account_log:" <> account_id

  @doc "The PubSub topic on which changes to an account's memberships are announced."
  def topic(account), do: "memberships:" <> Base.url_encode64(account, padding: false)

  @doc "The workspaces whose latest state has `account` as a member."
  @spec list(binary()) :: [binary()]
  def list(account) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.object_type == ^ObjectType.authorization_entry(),
      where: fragment("? = ANY(?)", ^account, o.account_ids),
      distinct: true,
      select: o.scope_id
    )
    |> Repo.all()
    |> Enum.filter(&member?(&1, account))
  end

  @doc "Whether the latest state of `workspace` has `account` as a member."
  @spec member?(binary(), binary()) :: boolean()
  def member?(workspace, account) do
    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        state = Protocol.workspace_view_state(view)

        not state.deleted and
          Enum.any?(state.members, fn {member, _role, _permissions} -> member == account end)

      _ ->
        false
    end
  end

  @doc "The active owners of `workspace`, in its latest state."
  @spec owners(binary()) :: [binary()]
  def owners(workspace) do
    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        case Protocol.workspace_view_state(view) do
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
        case Protocol.workspace_view_state(view) do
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

  @doc "Announces that the memberships of `accounts` may have changed."
  def changed(accounts) do
    Enum.each(accounts, &Phoenix.PubSub.broadcast(Refmd.PubSub, topic(&1), :memberships_changed))
  end
end
