defmodule Refmd.Publishing.Publication do
  @moduledoc """
  A document published as a public web page (`docs/sync.md`, section 8.4).
  Publication stores the document's plaintext by design (threat model, N10).
  `listed` says whether search engines may list the page, and `language` is
  the publisher's interface language, which the page states.
  """

  use Ecto.Schema

  import Ecto.Changeset

  @primary_key {:id, :binary_id, autogenerate: true}
  @foreign_key_type :binary_id
  @timestamps_opts [type: :utc_datetime_usec]

  schema "publications" do
    field :slug, :string
    field :site_slug, :string
    field :workspace, :binary
    field :resource, :binary
    field :title, :string
    field :html, :string
    field :listed, :boolean, default: false
    field :language, :string
    field :theme, :map
    field :description, :string
    field :toc, {:array, :map}, default: []

    timestamps()
  end

  @doc false
  def changeset(publication, attrs) do
    publication
    |> cast(attrs, [
      :slug,
      :site_slug,
      :workspace,
      :resource,
      :title,
      :html,
      :listed,
      :language,
      :theme,
      :description,
      :toc
    ])
    |> validate_required([:slug, :workspace, :resource, :title, :html])
    |> unique_constraint([:workspace, :resource], name: :publications_unique_resource_index)
    |> unique_constraint(:slug, name: :publications_unique_slug_index)
  end
end
