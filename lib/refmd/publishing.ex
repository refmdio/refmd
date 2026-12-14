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
         :ok <- if(byte_size(html) <= @max_html, do: :ok, else: {:error, :too_large}) do
      existing = find(workspace, resource)

      slug =
        if existing,
          do: existing.slug,
          else: Base.url_encode64(:crypto.strong_rand_bytes(12), padding: false)

      toc =
        Enum.map(toc_entries, fn {level, id, text} ->
          %{"level" => level, "id" => id, "text" => text}
        end)

      attrs = %{
        slug: slug,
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

      case upsert(attrs) do
        {:ok, publication} -> {:ok, publication.slug}
        error -> error
      end
    end
  end

  def publish(_request, _title, _markdown, _options), do: {:error, :too_large}

  @doc "Inserts or updates a publication row directly (used internally and in tests)."
  def upsert(attrs) do
    %Publication{}
    |> Publication.changeset(attrs)
    |> Repo.insert(
      on_conflict:
        {:replace, [:title, :html, :listed, :language, :theme, :description, :toc, :updated_at]},
      conflict_target: [:workspace, :resource],
      returning: true
    )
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

  defp find(workspace, resource) do
    Repo.one(from(p in Publication, where: p.workspace == ^workspace and p.resource == ^resource))
  end
end
