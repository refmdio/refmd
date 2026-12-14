defmodule Refmd.Sync.TrashedResource do
  @moduledoc """
  A resource that a member moved to the trash (`docs/sync.md`, section 8.4).
  """

  use Ecto.Schema

  import Ecto.Changeset

  @primary_key {:id, :binary_id, autogenerate: true}
  @foreign_key_type :binary_id

  schema "trashed_resources" do
    field :workspace, :binary
    field :resource, :binary
    # The account that moved the resource to the trash.
    field :trashed_by, :binary

    timestamps(inserted_at: :trashed_at, updated_at: false, type: :utc_datetime_usec)
  end

  @doc false
  def changeset(record, attrs) do
    record
    |> cast(attrs, [:workspace, :resource, :trashed_by])
    |> validate_required([:workspace, :resource])
    |> unique_constraint([:workspace, :resource],
      name: :trashed_resources_unique_resource_index
    )
  end
end
