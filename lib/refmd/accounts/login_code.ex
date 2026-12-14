defmodule Refmd.Accounts.LoginCode do
  @moduledoc """
  A one-time login code, sent by email (requirement F-ACCT-1) or issued by an
  operator (requirement F-ACCT-2). Only a keyed hash of the code is stored.
  """

  use Ecto.Schema

  import Ecto.Changeset

  @primary_key {:id, :binary_id, autogenerate: true}
  @foreign_key_type :binary_id

  @purposes [:email, :operator, :confirm, :delete_account, :password_reset, :email_change]

  schema "login_codes" do
    field :email, :string
    field :code_hash, :binary, redact: true
    field :purpose, Ecto.Enum, values: @purposes
    field :expires_at, :utc_datetime_usec
    field :attempts, :integer, default: 0

    timestamps(updated_at: false, type: :utc_datetime_usec)
  end

  @doc false
  def changeset(login_code, attrs) do
    login_code
    |> cast(attrs, [:email, :code_hash, :purpose, :expires_at])
    |> validate_required([:email, :code_hash, :purpose, :expires_at])
  end
end
