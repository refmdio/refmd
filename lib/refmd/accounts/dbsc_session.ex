defmodule Refmd.Accounts.DbscSession do
  @moduledoc """
  A browser session bound to a device-local key pair through W3C Device Bound
  Session Credentials (DBSC).
  """

  use Ecto.Schema

  @type t :: %__MODULE__{}

  @primary_key {:id, :binary_id, autogenerate: true}
  @foreign_key_type :binary_id

  schema "dbsc_sessions" do
    field :session_id, :string
    field :token_jti, :string
    field :public_key_jwk, :map
    field :alg, :string
    field :challenge, :string
    field :challenge_expires_at, :utc_datetime
    field :last_refreshed_at, :utc_datetime
    field :expires_at, :utc_datetime
    field :revoked_at, :utc_datetime

    belongs_to :user, Refmd.Accounts.User

    timestamps(type: :utc_datetime)
  end
end
