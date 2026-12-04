defmodule Refmd.Sync.Scope do
  @moduledoc """
  An account or a workspace, with the last position assigned to its objects.
  """

  use Ash.Resource,
    otp_app: :refmd,
    domain: Refmd.Sync,
    data_layer: AshPostgres.DataLayer

  postgres do
    table "scopes"
    repo Refmd.Repo
  end

  actions do
    defaults [:read]

    create :create do
      primary? true
      accept [:kind, :scope_id]
      upsert? true
      upsert_identity :unique_scope
      upsert_fields []
    end
  end

  attributes do
    attribute :kind, :atom do
      primary_key? true
      allow_nil? false
      public? true
      constraints one_of: [:account, :workspace]
    end

    attribute :scope_id, :binary do
      primary_key? true
      allow_nil? false
      public? true
    end

    attribute :last_position, :integer do
      allow_nil? false
      default 0
      public? true
    end
  end

  identities do
    identity :unique_scope, [:kind, :scope_id]
  end
end
