defmodule Refmd.Accounts.UserIdentity do
  @moduledoc """
  A user's linked identity at an external OAuth/OIDC provider (`strategy` and
  provider-issued `uid`).
  """

  use Ecto.Schema

  @primary_key {:id, :binary_id, autogenerate: true}
  @foreign_key_type :binary_id

  schema "user_identities" do
    field :strategy, :string
    field :uid, :string
    field :access_token, :string, redact: true
    field :access_token_expires_at, :utc_datetime_usec
    field :refresh_token, :string, redact: true

    belongs_to :user, Refmd.Accounts.User
  end
end
