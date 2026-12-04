defmodule Refmd.Sync.Publications do
  @moduledoc """
  Publishing and withdrawing documents by members holding `publish`
  (`docs/sync.md`, section 8.4).
  """

  require Ash.Query

  alias Refmd.Protocol
  alias Refmd.Sync.{Publication, ServerRequests}

  @max_markdown 4 * 1024 * 1024
  @max_html 8 * 1024 * 1024

  @doc """
  Publishes or republishes a document under a signed `publish` request whose
  content hash is the Markdown's; returns its public slug.
  """
  def publish(request, title, markdown)
      when byte_size(markdown) <= @max_markdown and byte_size(title) <= 1024 do
    hash = :crypto.hash(:sha384, markdown)
    matches = fn %{content: content} -> if content == hash, do: :ok, else: {:error, :invalid} end

    with {:ok, %{workspace: workspace, resource: resource}} <-
           ServerRequests.accept(request, [:publish], matches),
         html = Protocol.render_markdown(markdown),
         # Rendering can expand some input many times over.
         :ok <- if(byte_size(html) <= @max_html, do: :ok, else: {:error, :too_large}) do
      existing = find(workspace, resource)

      slug =
        if existing,
          do: existing.slug,
          else: Base.url_encode64(:crypto.strong_rand_bytes(12), padding: false)

      Publication
      |> Ash.Changeset.for_create(:publish, %{
        slug: slug,
        workspace: workspace,
        resource: resource,
        title: title,
        html: html
      })
      |> Ash.create(authorize?: false)
      |> case do
        {:ok, publication} -> {:ok, publication.slug}
        error -> error
      end
    end
  end

  def publish(_request, _title, _markdown), do: {:error, :too_large}

  @doc "Deletes the publication of a resource that is purged."
  def delete_resource(workspace, resource) do
    Publication
    |> Ash.Query.filter(workspace == ^workspace and resource == ^resource)
    |> Ash.bulk_destroy!(:destroy, %{}, authorize?: false, return_errors?: true)

    :ok
  end

  @doc "Withdraws a publication under a signed `withdraw` request."
  def withdraw(request) do
    with {:ok, %{workspace: workspace, resource: resource}} <-
           ServerRequests.accept(request, [:withdraw]) do
      case find(workspace, resource) do
        nil -> {:error, :not_found}
        publication -> Ash.destroy(publication, authorize?: false)
      end
    end
  end

  @doc "The publication with a public slug."
  def get(slug) do
    Publication |> Ash.Query.filter(slug == ^slug) |> Ash.read_one(authorize?: false)
  end

  defp find(workspace, resource) do
    Publication
    |> Ash.Query.filter(workspace == ^workspace and resource == ^resource)
    |> Ash.read_one!(authorize?: false)
  end
end
