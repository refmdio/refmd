defmodule Refmd.Sync.Guest do
  @moduledoc """
  A guest registered through a share link (`docs/sync.md`, section 9.1).
  """

  use Ash.Resource,
    otp_app: :refmd,
    domain: Refmd.Sync,
    data_layer: AshPostgres.DataLayer

  postgres do
    table "guests"
    repo Refmd.Repo

    custom_indexes do
      index [:workspace, :link]
    end
  end

  actions do
    defaults [:read, :destroy]

    create :register do
      primary? true
      accept [:workspace, :link, :certificate]
    end
  end

  attributes do
    uuid_primary_key :id
    attribute :workspace, :binary, allow_nil?: false, public?: true
    attribute :link, :binary, allow_nil?: false, public?: true
    # The guest certificate hash.
    attribute :certificate, :binary, allow_nil?: false, public?: true
    create_timestamp :registered_at
  end

  identities do
    identity :unique_certificate, [:certificate]
  end
end
