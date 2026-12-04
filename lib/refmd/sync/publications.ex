defmodule Refmd.Sync.Publications do
  @moduledoc """
  Publishing and withdrawing documents by members holding `publish`
  (`docs/sync.md`, section 8.4).
  """

  require Ash.Query

  alias Refmd.Protocol
  alias Refmd.Sync.{Publication, Scopes}

  # The bit of `publish` in a permission set.
  @publish 7
  @max_markdown 4 * 1024 * 1024
  @max_html 8 * 1024 * 1024

  @doc "Publishes or republishes a document; returns its public slug."
  def publish(account, workspace, resource, title, markdown)
      when byte_size(markdown) <= @max_markdown and byte_size(title) <= 1024 do
    with :ok <- authorize(account, workspace),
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

  def publish(_account, _workspace, _resource, _title, _markdown), do: {:error, :too_large}

  @doc "Deletes the publication of a resource that is purged."
  def delete_resource(workspace, resource) do
    Publication
    |> Ash.Query.filter(workspace == ^workspace and resource == ^resource)
    |> Ash.bulk_destroy!(:destroy, %{}, authorize?: false, return_errors?: true)

    :ok
  end

  @doc "Withdraws a publication."
  def withdraw(account, workspace, resource) do
    with :ok <- authorize(account, workspace) do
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

  defp authorize(account, workspace) do
    with {:ok, view} when view != nil <- Scopes.view(:workspace, workspace),
         {_, _, permissions} <-
           Enum.find(Protocol.workspace_view_state(view).members, fn {member, _, _} ->
             member == account
           end),
         true <- Bitwise.band(permissions, Bitwise.bsl(1, @publish)) != 0 do
      :ok
    else
      _ -> {:error, :forbidden}
    end
  end
end
