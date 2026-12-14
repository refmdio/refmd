defmodule Refmd.Accounts.Invitation do
  @moduledoc """
  An invitation of an email address to a workspace, held by the server until
  the invitee's account is a member (`docs/sync.md`, section 11.3). `grant` is
  the invitation as the inviting device signed it, naming the address and the
  role; clients check it before they add the account.
  """

  use Ecto.Schema

  import Ecto.Changeset

  @primary_key {:id, :binary_id, autogenerate: true}
  @foreign_key_type :binary_id

  schema "invitations" do
    field :email, :string
    field :inviter_account, :binary
    field :workspace, :binary
    field :grant, :binary
    field :accepted_account, :binary
    field :accepted_at, :utc_datetime_usec

    timestamps(updated_at: false, type: :utc_datetime_usec)
  end

  @doc false
  def changeset(invitation, attrs) do
    invitation
    |> cast(attrs, [:email, :inviter_account, :workspace, :grant])
    |> validate_required([:email, :inviter_account, :workspace])
    |> unique_constraint([:email, :workspace], name: :invitations_unique_invitation_index)
  end
end
