defmodule Refmd.Sync.AttachmentChunk do
  @moduledoc """
  An uploaded attachment chunk (`docs/sync.md`, section 12). Chunks that no
  stored manifest refers to are deleted after 24 hours.
  """

  use Ash.Resource,
    otp_app: :refmd,
    domain: Refmd.Sync,
    data_layer: AshPostgres.DataLayer

  postgres do
    table "attachment_chunks"
    repo Refmd.Repo
  end

  actions do
    defaults [:read, :destroy]

    create :upload do
      primary? true
      accept [:workspace, :attachment, :index, :size, :digest, :uploader]
      upsert? true
      upsert_identity :unique_chunk
      upsert_fields [:uploaded_at]
    end
  end

  attributes do
    uuid_primary_key :id
    attribute :workspace, :binary, allow_nil?: false, public?: true
    attribute :attachment, :binary, allow_nil?: false, public?: true
    attribute :index, :integer, allow_nil?: false, public?: true
    attribute :size, :integer, allow_nil?: false, public?: true
    # The SHA-384 hash of the chunk and the account that uploaded it.
    attribute :digest, :binary, public?: true
    attribute :uploader, :binary, public?: true
    attribute :manifest_position, :integer, public?: true
    create_timestamp :uploaded_at
  end

  identities do
    identity :unique_chunk, [:workspace, :attachment, :index]
  end
end
