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

    custom_indexes do
      index [:creator]
      index [:kind, :deleted_at]
    end
  end

  actions do
    defaults [:read]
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

    attribute :bytes, :integer do
      allow_nil? false
      default 0
      public? true
    end

    attribute :creator, :binary, public?: true
    attribute :deleted_at, :utc_datetime_usec, public?: true
  end

  identities do
    identity :unique_scope, [:kind, :scope_id]
  end
end
