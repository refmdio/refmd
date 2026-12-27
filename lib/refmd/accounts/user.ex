defmodule Refmd.Accounts.User do
  @moduledoc """
  A registered user. `account_id` is the identifier of the protocol account
  bound to the user (`docs/sync.md`, section 11.1).

  A user's email address is confirmed once someone proves they receive mail
  there: by a confirmation code after password registration, an email login
  code, an OpenID Connect provider that verified it, or an operator. Until
  then the user cannot sign in, and confirming the address another way
  discards the password that was set without that proof.
  """

  use Ecto.Schema

  import Ecto.Changeset

  @primary_key {:id, :binary_id, autogenerate: true}
  @foreign_key_type :binary_id
  @timestamps_opts [type: :utc_datetime_usec]

  @type t :: %__MODULE__{
          id: Ecto.UUID.t() | nil,
          email: String.t() | nil,
          handle: String.t() | nil,
          hashed_password: String.t() | nil,
          account_id: binary() | nil,
          disabled_at: DateTime.t() | nil,
          confirmed_at: DateTime.t() | nil,
          signed_out_at: DateTime.t() | nil,
          inserted_at: DateTime.t() | nil,
          updated_at: DateTime.t() | nil
        }

  schema "users" do
    field :email, :string
    field :handle, :string
    field :hashed_password, :string, redact: true
    field :account_id, :binary
    field :disabled_at, :utc_datetime_usec
    field :confirmed_at, :utc_datetime_usec
    field :signed_out_at, :utc_datetime_usec

    timestamps()
  end

  @doc false
  def email_changeset(user, attrs) do
    user
    |> cast(attrs, [:email, :confirmed_at])
    |> validate_required([:email])
    |> unique_constraint(:email, name: :users_unique_email_index)
  end

  @doc false
  def account_changeset(user, account_id) do
    user
    |> change(account_id: account_id)
    |> validate_required([:account_id])
    |> unique_constraint(:account_id, name: :users_unique_account_index)
  end

  @doc false
  def handle_changeset(user, handle) do
    user
    |> change(handle: handle)
    |> validate_required([:handle])
    |> unique_constraint(:handle, name: :users_unique_handle_index)
  end

  @doc "Whether a credential issued at `issued_ms` predates the user's sign-out."
  @spec revoked?(t(), integer() | nil) :: boolean()
  def revoked?(%__MODULE__{signed_out_at: nil}, _issued_ms), do: false
  def revoked?(_user, nil), do: true

  def revoked?(%__MODULE__{signed_out_at: signed_out_at}, issued_ms),
    do: issued_ms < DateTime.to_unix(signed_out_at, :millisecond)
end
