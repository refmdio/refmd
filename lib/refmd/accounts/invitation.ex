defmodule Refmd.Accounts.Invitation do
  @moduledoc """
  An invitation of an email address to a workspace, held by the server until
  the invitee's account is a member (`docs/sync.md`, section 11.3). `grant` is
  the invitation as the inviting device signed it, naming the address and the
  role; clients check it before they add the account.
  """

  use Ash.Resource,
    otp_app: :refmd,
    domain: Refmd.Accounts,
    data_layer: AshPostgres.DataLayer

  postgres do
    table "invitations"
    repo Refmd.Repo
  end

  actions do
    defaults [:read]

    create :create do
      primary? true
      accept [:email, :inviter_account, :workspace, :grant]
    end

    update :accept do
      argument :account, :binary, allow_nil?: false
      change set_attribute(:accepted_account, arg(:account))
      change set_attribute(:accepted_at, &DateTime.utc_now/0)
    end

    destroy :destroy do
      primary? true
    end
  end

  attributes do
    uuid_primary_key :id
    attribute :email, :ci_string, allow_nil?: false, public?: true
    attribute :inviter_account, :binary, allow_nil?: false, public?: true
    attribute :workspace, :binary, allow_nil?: false, public?: true
    attribute :grant, :binary, public?: true
    attribute :accepted_account, :binary, public?: true
    attribute :accepted_at, :utc_datetime_usec, public?: true
    create_timestamp :inserted_at
  end

  identities do
    identity :unique_invitation, [:email, :workspace]
  end
end
