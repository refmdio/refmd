defmodule Refmd.Sync.TrashedResource do
  @moduledoc """
  A resource that a member moved to the trash (`docs/sync.md`, section 8.4).
  """

  use Ash.Resource,
    otp_app: :refmd,
    domain: Refmd.Sync,
    data_layer: AshPostgres.DataLayer

  postgres do
    table "trashed_resources"
    repo Refmd.Repo
  end

  actions do
    defaults [:read, :destroy]

    create :trash do
      primary? true
      accept [:workspace, :resource, :trashed_by]
      upsert? true
      upsert_identity :unique_resource
      upsert_fields []
    end
  end

  attributes do
    uuid_primary_key :id
    attribute :workspace, :binary, allow_nil?: false, public?: true
    attribute :resource, :binary, allow_nil?: false, public?: true
    # The account that moved the resource to the trash.
    attribute :trashed_by, :binary, public?: true
    create_timestamp :trashed_at
  end

  identities do
    identity :unique_resource, [:workspace, :resource]
  end
end
