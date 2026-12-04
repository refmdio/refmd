defmodule Refmd.Sync.StoredObject do
  @moduledoc """
  An object stored in a scope, with the fields the server derives from it to
  deliver it (`docs/sync.md`, sections 3 and 5).
  """

  use Ash.Resource,
    otp_app: :refmd,
    domain: Refmd.Sync,
    data_layer: AshPostgres.DataLayer

  postgres do
    table "objects"
    repo Refmd.Repo

    custom_indexes do
      index [:scope_kind, :scope_id, :digest]

      # A content header's sequence number is unique per signer and resource.
      index [:scope_kind, :scope_id, :resource_id, :signer_certificate, :header_sequence],
        unique: true,
        name: "objects_unique_header_sequence_index",
        where: "header_sequence IS NOT NULL"

      index [:recipient_account]
      index [:recipient_guest]
    end
  end

  actions do
    defaults [:read]
  end

  attributes do
    integer_primary_key :id

    attribute :scope_kind, :atom do
      allow_nil? false
      public? true
      constraints one_of: [:account, :workspace]
    end

    attribute :scope_id, :binary, allow_nil?: false, public?: true
    attribute :position, :integer, allow_nil?: false, public?: true
    attribute :object_type, :integer, allow_nil?: false, public?: true
    attribute :bytes, :binary, allow_nil?: false, public?: true
    attribute :digest, :binary, allow_nil?: false, public?: true
    attribute :stored_at, :utc_datetime_usec, allow_nil?: false, public?: true
    attribute :resource_ids, {:array, :binary}, allow_nil?: false, default: [], public?: true
    # The resource of a content change.
    attribute :resource_id, :binary, public?: true
    attribute :signer_certificate, :binary, public?: true
    attribute :header_sequence, :integer, public?: true
    attribute :recipient_account, :binary, public?: true
    attribute :recipient_guest, :binary, public?: true
    attribute :link, :binary, public?: true
    # The accounts an authorization log entry names.
    attribute :account_ids, {:array, :binary}, allow_nil?: false, default: [], public?: true
    attribute :deleted_at, :utc_datetime_usec, public?: true
  end

  identities do
    identity :unique_position, [:scope_kind, :scope_id, :position]
  end
end
