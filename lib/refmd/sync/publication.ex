defmodule Refmd.Sync.Publication do
  @moduledoc """
  A document published as a public web page (`docs/sync.md`, section 8.4).
  Publication stores the document's plaintext by design (threat model, N10).
  `listed` says whether search engines may list the page, and `language` is
  the publisher's interface language, which the page states.
  """

  use Ash.Resource,
    otp_app: :refmd,
    domain: Refmd.Sync,
    data_layer: AshPostgres.DataLayer

  postgres do
    table "publications"
    repo Refmd.Repo
  end

  actions do
    defaults [:read, :destroy]

    create :publish do
      primary? true

      accept [
        :slug,
        :workspace,
        :resource,
        :title,
        :html,
        :listed,
        :language,
        :theme,
        :description,
        :toc
      ]

      upsert? true
      upsert_identity :unique_resource
      upsert_fields [:title, :html, :listed, :language, :theme, :description, :toc, :updated_at]
    end
  end

  attributes do
    uuid_primary_key :id
    attribute :slug, :string, allow_nil?: false, public?: true
    attribute :workspace, :binary, allow_nil?: false, public?: true
    attribute :resource, :binary, allow_nil?: false, public?: true
    attribute :title, :string, allow_nil?: false, public?: true
    attribute :html, :string, allow_nil?: false, public?: true
    attribute :listed, :boolean, allow_nil?: false, default: false, public?: true
    attribute :language, :string, public?: true
    attribute :theme, :map, public?: true
    attribute :description, :string, public?: true
    attribute :toc, {:array, :map}, allow_nil?: false, default: [], public?: true
    create_timestamp :inserted_at
    update_timestamp :updated_at
  end

  identities do
    identity :unique_resource, [:workspace, :resource]
    identity :unique_slug, [:slug]
  end
end
