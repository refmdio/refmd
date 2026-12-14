defmodule Refmd.Accounts.Passkey do
  @moduledoc """
  A WebAuthn credential that signs a user in. The public key is stored as its
  COSE encoding.
  """

  use Ecto.Schema

  import Ecto.Changeset

  @primary_key {:id, :binary_id, autogenerate: true}
  @foreign_key_type :binary_id

  schema "passkeys" do
    field :credential_id, :binary
    field :public_key, :binary
    field :sign_count, :integer, default: 0
    field :label, :string
    field :last_used_at, :utc_datetime_usec

    belongs_to :user, Refmd.Accounts.User

    timestamps(updated_at: false, type: :utc_datetime_usec)
  end

  @doc false
  def create_changeset(passkey, attrs) do
    passkey
    |> cast(attrs, [:user_id, :credential_id, :public_key, :sign_count, :label])
    |> validate_required([:user_id, :credential_id, :public_key, :sign_count])
    |> unique_constraint(:credential_id, name: :passkeys_unique_credential_index)
  end
end
