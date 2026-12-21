defmodule Refmd.Accounts.Token do
  @moduledoc """
  Browser session tokens stored so that individual sessions or all sessions
  of a user can be listed and revoked.
  """

  use Ecto.Schema

  @type t :: %__MODULE__{}

  @primary_key {:jti, :string, autogenerate: false}

  schema "tokens" do
    field :subject, :string
    field :purpose, :string
    field :expires_at, :utc_datetime
    field :extra_data, :map

    timestamps(inserted_at: :created_at, updated_at: :updated_at, type: :utc_datetime_usec)
  end
end
