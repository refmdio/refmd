defmodule Refmd.Publishing do
  @moduledoc """
  Publishing and withdrawing documents as public web pages by members holding
  `publish` (`docs/sync.md`, section 8.4).
  """

  import Ecto.Query

  alias Refmd.Publishing.Publication
  alias Refmd.Renderer
  alias Refmd.Repo
  alias Refmd.Sync.{Memberships, ServerRequests}

  @max_markdown 4 * 1024 * 1024
  @max_html 8 * 1024 * 1024

  # A BCP 47 language tag, as far as a page's `lang` attribute needs: a
  # primary language of two or three letters, then subtags of up to eight
  # letters or digits.
  @language ~r/\A[A-Za-z]{2,3}(-[A-Za-z0-9]{1,8}){0,7}\z/

  @hex_color ~r/\A#[0-9a-fA-F]{6}([0-9a-fA-F]{2})?\z/
  @font_name ~r/\A[A-Za-z0-9][A-Za-z0-9 \-]{0,63}\z/
  @custom_slug ~r/\A[a-z0-9](?:[a-z0-9-]{0,62}[a-z0-9])?\z/
  @reserved_slugs ~w(site feed.xml og.png sitemap.xml)
  @palette_keys ~w(bg fg muted accent border surface code_bg code_fg quote_border)
  @theme_modes ~w(system light dark)

  @doc """
  Publishes or republishes a document under a signed `publish` request whose
  content hash is the Markdown's; returns its public slug. `options` may give
  `listed`, whether search engines may list the page (default false),
  `language`, the publisher's language tag (ignored unless well formed), and
  `theme`, a validated theme token map for the published page.
  """
  def publish(request, title, markdown, options \\ [])

  def publish(request, title, markdown, options)
      when byte_size(markdown) <= @max_markdown and byte_size(title) <= 1024 do
    hash = :crypto.hash(:sha384, markdown)
    matches = fn %{content: content} -> if content == hash, do: :ok, else: {:error, :invalid} end

    with {:ok, %{workspace: workspace, resource: resource}} <-
           ServerRequests.accept(request, [:publish], matches),
         {html, description, toc_entries} = Renderer.render_publication(markdown),
         # Rendering can expand some input many times over.
         :ok <- if(byte_size(html) <= @max_html, do: :ok, else: {:error, :too_large}),
         existing = find(workspace, resource),
         {:ok, slug} <- resolve_slug(Keyword.get(options, :slug), existing),
         {:ok, site_slug} <-
           resolve_site_slug(Keyword.get(options, :site_slug), workspace, existing) do
      toc =
        Enum.map(toc_entries, fn {level, id, text} ->
          %{"level" => level, "id" => id, "text" => text}
        end)

      attrs = %{
        slug: slug,
        site_slug: site_slug,
        workspace: workspace,
        resource: resource,
        title: title,
        html: html,
        listed: Keyword.get(options, :listed) == true,
        language: language(Keyword.get(options, :language)),
        theme: sanitize_theme(Keyword.get(options, :theme)),
        description: description,
        toc: toc
      }

      case claim_and_upsert(attrs) do
        {:ok, publication} ->
          {:ok, publication.slug}

        {:error, :slug_taken} ->
          {:error, :slug_taken}

        {:error, %Ecto.Changeset{errors: errors} = cs} ->
          if Keyword.has_key?(errors, :slug), do: {:error, :slug_taken}, else: {:error, cs}

        error ->
          error
      end
    end
  end

  def publish(_request, _title, _markdown, _options), do: {:error, :too_large}

  @doc "Inserts or updates a publication row directly (used internally and in tests)."
  def upsert(attrs) do
    claim_and_upsert(attrs)
  end

  defp claim_and_upsert(attrs) do
    Repo.transaction(fn ->
      site_slug = attrs[:site_slug] || attrs["site_slug"]
      workspace = attrs[:workspace] || attrs["workspace"]

      if is_binary(site_slug) and site_slug != "" and is_binary(workspace) do
        case claim_site_slug(site_slug, workspace) do
          :ok -> :ok
          {:error, :slug_taken} -> Repo.rollback(:slug_taken)
        end
      end

      result =
        %Publication{}
        |> Publication.changeset(attrs)
        |> Repo.insert(
          on_conflict:
            {:replace,
             [
               :slug,
               :site_slug,
               :title,
               :html,
               :listed,
               :language,
               :theme,
               :description,
               :toc,
               :updated_at
             ]},
          conflict_target: [:workspace, :resource],
          returning: true
        )

      case result do
        {:ok, publication} -> publication
        {:error, cs} -> Repo.rollback(cs)
      end
    end)
  end

  defp claim_site_slug(site_slug, workspace) do
    now = DateTime.utc_now()

    _ =
      Repo.query(
        """
        INSERT INTO publication_sites (site_slug, workspace, inserted_at, updated_at)
        VALUES ($1, $2, $3, $3)
        ON CONFLICT (site_slug) DO NOTHING
        """,
        [site_slug, workspace, now]
      )

    case Repo.query("SELECT workspace FROM publication_sites WHERE site_slug = $1", [site_slug]) do
      {:ok, %{rows: [[^workspace]]}} -> :ok
      _ -> {:error, :slug_taken}
    end
  end

  @doc "Validates a custom URL-safe slug (lowercase ASCII letters, digits, hyphens)."
  def valid_slug?(slug) when is_binary(slug) do
    Regex.match?(@custom_slug, slug) and slug not in @reserved_slugs
  end

  def valid_slug?(_), do: false

  defp resolve_slug(nil, %Publication{slug: slug}), do: {:ok, slug}
  defp resolve_slug("", %Publication{slug: slug}), do: {:ok, slug}

  defp resolve_slug(nil, nil),
    do: {:ok, Base.url_encode64(:crypto.strong_rand_bytes(12), padding: false)}

  defp resolve_slug("", nil),
    do: {:ok, Base.url_encode64(:crypto.strong_rand_bytes(12), padding: false)}

  defp resolve_slug(raw, existing) when is_binary(raw) do
    slug = raw |> String.trim() |> String.downcase()

    cond do
      not valid_slug?(slug) ->
        {:error, :invalid_slug}

      true ->
        case Repo.one(from(p in Publication, where: p.slug == ^slug)) do
          nil ->
            {:ok, slug}

          %Publication{id: id} ->
            if existing && existing.id == id, do: {:ok, slug}, else: {:error, :slug_taken}
        end
    end
  end

  defp resolve_slug(_, _), do: {:error, :invalid_slug}

  defp resolve_site_slug(nil, _workspace, %Publication{site_slug: site_slug}),
    do: {:ok, site_slug}

  defp resolve_site_slug(nil, _workspace, nil), do: {:ok, nil}
  defp resolve_site_slug("", _workspace, _), do: {:ok, nil}

  defp resolve_site_slug(raw, workspace, _existing) when is_binary(raw) do
    slug = raw |> String.trim() |> String.downcase()

    cond do
      not valid_slug?(slug) ->
        {:error, :invalid_slug}

      site_owned_by_other?(slug, workspace) ->
        {:error, :slug_taken}

      true ->
        {:ok, slug}
    end
  end

  defp resolve_site_slug(_, _, _), do: {:error, :invalid_slug}

  defp site_owned_by_other?(site_slug, workspace) do
    case Repo.query("SELECT workspace FROM publication_sites WHERE site_slug = $1", [site_slug]) do
      {:ok, %{rows: [[owner]]}} ->
        owner != workspace

      _ ->
        Repo.exists?(
          from(p in Publication,
            where: p.site_slug == ^site_slug and p.workspace != ^workspace
          )
        )
    end
  end

  @doc "Validates and normalizes a publication theme token map, or returns nil."
  def sanitize_theme(%{} = theme) do
    mode =
      case theme["mode"] do
        m when m in @theme_modes -> m
        _ -> "system"
      end

    light = sanitize_palette(theme["light"])
    dark = sanitize_palette(theme["dark"])

    if map_size(light) == 0 and map_size(dark) == 0 and mode == "system" do
      nil
    else
      %{
        "mode" => mode,
        "name" => sanitize_name(theme["name"]),
        "light" => light,
        "dark" => dark,
        "font_sans" => sanitize_font(theme["font_sans"]),
        "font_mono" => sanitize_font(theme["font_mono"])
      }
      |> Enum.reject(fn {_k, v} -> is_nil(v) or v == %{} end)
      |> Map.new()
    end
  end

  def sanitize_theme(_), do: nil

  defp sanitize_palette(%{} = palette) do
    @palette_keys
    |> Enum.reduce(%{}, fn key, acc ->
      case palette[key] do
        value when is_binary(value) ->
          if Regex.match?(@hex_color, value), do: Map.put(acc, key, value), else: acc

        _ ->
          acc
      end
    end)
  end

  defp sanitize_palette(_), do: %{}

  defp sanitize_font(name) when is_binary(name) do
    trimmed = String.trim(name)
    if Regex.match?(@font_name, trimmed), do: trimmed, else: nil
  end

  defp sanitize_font(_), do: nil

  defp sanitize_name(name) when is_binary(name) do
    trimmed = String.trim(name)
    if trimmed != "" and String.length(trimmed) <= 64, do: trimmed, else: nil
  end

  defp sanitize_name(_), do: nil

  @doc "A well-formed language tag, or nil."
  def language(tag) when is_binary(tag) and byte_size(tag) <= 35 do
    if Regex.match?(@language, tag), do: tag
  end

  def language(_tag), do: nil

  @doc """
  The publication of a resource for a member of its workspace, or
  `{:error, :not_found}` both when there is none and when `account` is not a
  member, so that others learn nothing.
  """
  def status(workspace, resource, account) do
    with true <- is_binary(account) and Memberships.member?(workspace, account),
         %Publication{} = publication <- find(workspace, resource) do
      {:ok, publication}
    else
      _ -> {:error, :not_found}
    end
  end

  @doc "Lists every active publication in `workspace` for a member."
  def list_workspace(workspace, account) do
    if is_binary(account) and Memberships.member?(workspace, account) do
      publications =
        from(p in Publication,
          where: p.workspace == ^workspace,
          order_by: [desc: p.updated_at]
        )
        |> Repo.all()

      {:ok, publications}
    else
      {:error, :forbidden}
    end
  end

  @doc "Deletes the publication of a resource that is purged."
  def delete_resource(workspace, resource) do
    from(p in Publication, where: p.workspace == ^workspace and p.resource == ^resource)
    |> Repo.delete_all()

    :ok
  end

  @doc "Deletes every publication belonging to a deleted workspace."
  def delete_workspace(workspace) do
    from(p in Publication, where: p.workspace == ^workspace)
    |> Repo.delete_all()

    _ = Repo.query("DELETE FROM publication_sites WHERE workspace = $1", [workspace])

    :ok
  end

  @doc "Withdraws a publication under a signed `withdraw` request."
  def withdraw(request) do
    with {:ok, %{workspace: workspace, resource: resource}} <-
           ServerRequests.accept(request, [:withdraw]) do
      case find(workspace, resource) do
        nil -> {:error, :not_found}
        publication -> Repo.delete(publication)
      end
    end
  end

  @doc "The publication with a public slug."
  def get(slug) do
    case Repo.one(from(p in Publication, where: p.slug == ^slug)) do
      %Publication{} = publication -> {:ok, publication}
      nil -> {:ok, nil}
    end
  end

  @doc "Lists published pages grouped under a folder/site slug, newest first (excludes large `html`/`toc` blobs)."
  def list_site(site_slug, limit \\ 500) when is_binary(site_slug) do
    from(p in Publication,
      where: p.site_slug == ^site_slug,
      order_by: [desc: p.updated_at, asc: p.title],
      limit: ^limit,
      select: %{
        slug: p.slug,
        site_slug: p.site_slug,
        title: p.title,
        description: p.description,
        listed: p.listed,
        language: p.language,
        theme: p.theme,
        updated_at: p.updated_at
      }
    )
    |> Repo.all()
  end

  @doc "Lists all search-engine-listed publications for `/sitemap.xml` (excludes large `html`/`toc` blobs)."
  def list_listed(limit \\ 5_000) do
    from(p in Publication,
      where: p.listed == true,
      order_by: [desc: p.updated_at],
      limit: ^limit,
      select: %{
        slug: p.slug,
        site_slug: p.site_slug,
        updated_at: p.updated_at
      }
    )
    |> Repo.all()
  end

  defp find(workspace, resource) do
    Repo.one(from(p in Publication, where: p.workspace == ^workspace and p.resource == ^resource))
  end
end
