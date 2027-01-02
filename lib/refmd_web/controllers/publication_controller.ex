defmodule RefmdWeb.PublicationController do
  @moduledoc """
  Publishing documents and serving published pages (`docs/sync.md`,
  section 8.4). Published pages are served without scripts, from the origin
  configured for publications when one is set.
  """

  use RefmdWeb, :controller

  import RefmdWeb.ApiHelpers

  alias Refmd.Publishing
  alias RefmdWeb.ScopeStream
  alias RefmdWeb.Views.Publication.HTML, as: PublicationHTML
  alias RefmdWeb.Views.Publication.OG, as: PublicationOG

  def publish(conn, %{"request" => request, "title" => title, "markdown" => markdown} = params)
      when is_binary(request) and is_binary(title) and is_binary(markdown) do
    options = [
      listed: params["listed"] == true,
      language: params["language"],
      theme: params["theme"],
      slug: params["slug"],
      site_slug: params["site_slug"]
    ]

    with {:ok, request} <- Base.decode64(request),
         {:ok, slug} <- Publishing.publish(request, title, markdown, options) do
      payload = %{slug: slug, url: public_url(slug)}

      payload =
        case Publishing.get(slug) do
          {:ok, %{site_slug: site}} when is_binary(site) and site != "" ->
            Map.put(payload, :site_url, publication_base_url() <> "/p/site/" <> site)

          _ ->
            payload
        end

      json(conn, payload)
    else
      error -> failure(conn, error)
    end
  end

  def publish(conn, _params), do: failure(conn, :invalid)

  @doc """
  The address of a resource's publication and whether search engines may
  list it, for members of its workspace; 404 otherwise.
  """
  def status(conn, %{"workspace" => workspace, "resource" => resource})
      when is_binary(workspace) and is_binary(resource) do
    account = conn.assigns.current_user.account_id

    with {:ok, workspace} <- ScopeStream.decode_id(workspace),
         {:ok, resource} <- ScopeStream.decode_id(resource),
         {:ok, publication} <- Publishing.status(workspace, resource, account) do
      json(conn, %{url: public_url(publication.slug), listed: publication.listed})
    else
      {:error, :not_found} -> failure(conn, {:error, :not_found})
      _ -> failure(conn, :invalid)
    end
  end

  def status(conn, _params), do: failure(conn, :invalid)

  def withdraw(conn, %{"request" => request}) when is_binary(request) do
    with {:ok, request} <- Base.decode64(request),
         {:ok, _} <- wrap(Publishing.withdraw(request)) do
      send_resp(conn, 204, "")
    else
      error -> failure(conn, error)
    end
  end

  def withdraw(conn, _params), do: failure(conn, :invalid)

  @doc "Lists every active publication in `workspace` for a member."
  def list(conn, %{"workspace" => encoded}) do
    account = conn.assigns.current_user.account_id

    with {:ok, <<_::128>> = workspace} <- Base.url_decode64(encoded, padding: false),
         {:ok, publications} <- Publishing.list_workspace(workspace, account) do
      json(conn, %{
        publications:
          Enum.map(publications, fn pub ->
            %{
              resource: Base.url_encode64(pub.resource, padding: false),
              slug: pub.slug,
              url: public_url(pub.slug),
              title: pub.title,
              listed: pub.listed,
              updated_at: DateTime.to_iso8601(pub.updated_at)
            }
          end)
      })
    else
      {:error, :forbidden} -> failure(conn, {:error, :forbidden})
      _ -> failure(conn, :invalid)
    end
  end

  def show(conn, %{"slug" => slug}) do
    with true <- publication_host?(conn),
         {:ok, %{} = publication} <- Publishing.get(slug) do
      conn
      |> put_publication_headers(
        "default-src 'none'; img-src data: https:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
      )
      |> put_resp_header("cache-control", "public, max-age=60, stale-while-revalidate=300")
      |> robots(publication)
      |> send_resp(200, PublicationHTML.page(publication, public_url(publication.slug)))
    else
      _ -> not_published(conn)
    end
  end

  @doc "Serves the index page for a folder/site publication group (`/p/site/:site_slug`)."
  def site(conn, %{"site_slug" => site_slug}) do
    with true <- publication_host?(conn),
         publications when publications != [] <- Publishing.list_site(site_slug) do
      listed_only = Enum.filter(publications, & &1.listed)

      {visible, indexed?} =
        if listed_only != [], do: {listed_only, true}, else: {publications, false}

      conn =
        conn
        |> put_publication_headers(
          "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
        )
        |> put_resp_header("cache-control", "public, max-age=60, stale-while-revalidate=300")

      conn =
        if indexed?,
          do: conn,
          else: put_resp_header(conn, "x-robots-tag", "noindex, nofollow")

      send_resp(
        conn,
        200,
        PublicationHTML.site_index_page(site_slug, visible, publication_base_url())
      )
    else
      _ -> not_published(conn)
    end
  end

  @doc "Serves an RSS 2.0 feed for a folder/site publication group (`/p/site/:site_slug/feed.xml`)."
  def site_feed(conn, %{"site_slug" => site_slug}) do
    with true <- publication_host?(conn),
         publications when publications != [] <- Publishing.list_site(site_slug) do
      base = publication_base_url()
      listed_only = Enum.filter(publications, & &1.listed)

      {visible, indexed?} =
        if listed_only != [], do: {listed_only, true}, else: {publications, false}

      conn =
        conn
        |> put_resp_header("x-content-type-options", "nosniff")
        |> put_resp_header("referrer-policy", "no-referrer")
        |> put_resp_header("cache-control", "public, max-age=60, stale-while-revalidate=300")
        |> put_resp_content_type("application/rss+xml")

      conn =
        if indexed?,
          do: conn,
          else: put_resp_header(conn, "x-robots-tag", "noindex, nofollow")

      send_resp(
        conn,
        200,
        PublicationHTML.rss_feed(site_slug, "#{base}/p/site/#{site_slug}", visible, base)
      )
    else
      _ -> send_resp(conn, 404, "")
    end
  end

  @doc "Serves an RSS 2.0 feed for a published document (or its site group if part of one)."
  def feed(conn, %{"slug" => slug}) do
    with true <- publication_host?(conn),
         {:ok, %{} = publication} <- Publishing.get(slug) do
      base = publication_base_url()

      {title, url, items} =
        if is_binary(publication.site_slug) and publication.site_slug != "" do
          site_items = Publishing.list_site(publication.site_slug)
          listed_only = Enum.filter(site_items, & &1.listed)
          visible = if listed_only != [], do: listed_only, else: site_items
          {publication.site_slug, "#{base}/p/site/#{publication.site_slug}", visible}
        else
          {publication.title, public_url(publication.slug), [publication]}
        end

      conn =
        conn
        |> put_resp_header("x-content-type-options", "nosniff")
        |> put_resp_header("referrer-policy", "no-referrer")
        |> put_resp_header("cache-control", "public, max-age=60, stale-while-revalidate=300")
        |> put_resp_content_type("application/rss+xml")

      conn =
        if Enum.any?(items, & &1.listed),
          do: conn,
          else: put_resp_header(conn, "x-robots-tag", "noindex, nofollow")

      send_resp(conn, 200, PublicationHTML.rss_feed(title, url, items, base))
    else
      _ -> send_resp(conn, 404, "")
    end
  end

  @doc "Serves `/sitemap.xml` listing all search-engine-listed publications and sites."
  def sitemap(conn, _params) do
    if publication_host?(conn) do
      publications = Publishing.list_listed()

      conn
      |> put_resp_header("x-content-type-options", "nosniff")
      |> put_resp_header("referrer-policy", "no-referrer")
      |> put_resp_header("cache-control", "public, max-age=300, stale-while-revalidate=600")
      |> put_resp_content_type("application/xml")
      |> send_resp(200, PublicationHTML.sitemap_xml(publications, publication_base_url()))
    else
      send_resp(conn, 404, "")
    end
  end

  @doc "Serves the dynamically rendered 1200x630 Open Graph PNG card for a publication."
  def og_image(conn, %{"slug" => slug}) do
    with true <- publication_host?(conn),
         {:ok, %{} = publication} <- Publishing.get(slug) do
      url = public_url(publication.slug)
      etag = PublicationOG.etag(publication, url)

      conn =
        conn
        |> put_resp_header("etag", etag)
        |> put_resp_header("cache-control", "public, max-age=3600, stale-while-revalidate=86400")
        |> put_resp_header("x-content-type-options", "nosniff")
        |> put_resp_header("referrer-policy", "no-referrer")
        |> robots(publication)

      if etag_matches?(conn, etag) do
        send_resp(conn, 304, "")
      else
        case PublicationOG.render_png(publication, url) do
          {:ok, png} ->
            conn
            |> put_resp_content_type("image/png", nil)
            |> send_resp(200, png)

          {:error, _reason} ->
            send_resp(conn, 500, "")
        end
      end
    else
      _ -> send_resp(conn, 404, "")
    end
  end

  defp etag_matches?(conn, etag) do
    conn
    |> get_req_header("if-none-match")
    |> Enum.any?(fn header ->
      header
      |> String.split(",")
      |> Enum.map(&String.trim/1)
      |> Enum.any?(&(&1 == etag or &1 == "W/" <> etag or &1 == "*"))
    end)
  end

  # A complete page in the visitor's language, under the same policy as
  # published pages, without links into the client's origin.
  defp not_published(conn) do
    conn
    |> put_publication_headers(
      "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    )
    |> send_resp(404, PublicationHTML.not_published_page())
  end

  defp put_publication_headers(conn, csp) do
    conn
    |> put_resp_header("content-security-policy", csp)
    |> put_resp_header("x-content-type-options", "nosniff")
    |> put_resp_header("referrer-policy", "no-referrer")
    |> put_resp_content_type("text/html")
  end

  # With a separate origin configured, pages are served only there, so that
  # published content never shares the web client's origin.
  defp publication_host?(conn) do
    case Application.get_env(:refmd, :publication_url) do
      nil -> true
      url -> URI.parse(url).host == conn.host
    end
  end

  # Search engines are asked not to list a page unless its publisher allowed
  # it.
  defp robots(conn, %{listed: true}), do: conn
  defp robots(conn, _publication), do: put_resp_header(conn, "x-robots-tag", "noindex, nofollow")

  defp publication_base_url do
    Application.get_env(:refmd, :publication_url) || RefmdWeb.Endpoint.url()
  end

  defp public_url(slug) do
    publication_base_url() <> "/p/" <> slug
  end

  defp wrap({:ok, value}), do: {:ok, value}
  defp wrap(:ok), do: {:ok, nil}
  defp wrap(error), do: error

  defp failure(conn, {:error, reason})
       when reason in [:forbidden, :expired, :invalid_signer, :replayed, :deleted],
       do: conn |> put_status(403) |> json(%{error: to_string(reason)})

  defp failure(conn, {:error, :slug_taken}),
    do: conn |> put_status(409) |> json(%{error: "slug_taken"})

  defp failure(conn, {:error, :invalid_slug}),
    do: conn |> put_status(422) |> json(%{error: "invalid_slug"})

  defp failure(conn, {:error, :not_found}), do: not_found(conn)
  defp failure(conn, {:error, :too_large}), do: too_large(conn)
  defp failure(conn, _), do: bad_request(conn)
end
