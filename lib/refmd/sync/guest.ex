defmodule Refmd.Sync.Guest do
  @moduledoc """
  A guest registered through a share link (`docs/sync.md`, section 9.1).
  """

  use Ecto.Schema

  import Ecto.Changeset

  @primary_key {:id, :binary_id, autogenerate: true}
  @foreign_key_type :binary_id

  schema "guests" do
    field :workspace, :binary
    field :link, :binary
    # The guest certificate hash.
    field :certificate, :binary

    timestamps(inserted_at: :registered_at, updated_at: false, type: :utc_datetime_usec)
  end

  @doc false
  def changeset(guest, attrs) do
    guest
    |> cast(attrs, [:workspace, :link, :certificate])
    |> validate_required([:workspace, :link, :certificate])
    |> unique_constraint(:certificate, name: :guests_unique_certificate_index)
  end
end
