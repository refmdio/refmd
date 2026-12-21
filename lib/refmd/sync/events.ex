defmodule Refmd.Sync.Events do
  @moduledoc """
  Pure scope naming, PubSub topic helpers, and membership projection utilities
  shared across `Refmd.Sync.*` without pulling in `Refmd.Sync.ScopeServer` or
  `Refmd.Sync.Scopes`.
  """

  @registry Refmd.Sync.Registry
  @owner_role <<0::128>>

  @doc false
  def scope_via(kind, id), do: {:via, Registry, {@registry, {kind, id}}}

  @doc "The PubSub topic on which a scope announces stored objects."
  def scope_topic(kind, id), do: "scope:#{kind}:" <> Base.url_encode64(id, padding: false)

  @doc "The PubSub topic on which account log updates are announced."
  @spec account_log_topic(binary()) :: String.t()
  def account_log_topic(account_id), do: "account_log:" <> account_id

  @doc "The PubSub topic on which changes to an account's memberships are announced."
  def memberships_topic(account),
    do: "memberships:" <> Base.url_encode64(account, padding: false)

  @doc "Announces that the memberships of `accounts` may have changed."
  def memberships_changed(accounts) do
    Enum.each(
      accounts,
      &Phoenix.PubSub.broadcast(Refmd.PubSub, memberships_topic(&1), :memberships_changed)
    )
  end

  @doc "Extracts owner account IDs from a workspace view's `members` list."
  @spec owners_from_members([{binary(), binary(), integer()}]) :: [binary()]
  def owners_from_members(members) do
    for {member, @owner_role, _permissions} <- members, do: member
  end
end
