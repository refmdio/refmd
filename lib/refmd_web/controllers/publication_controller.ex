defmodule RefmdWeb.PublicationController do
  @moduledoc """
  Publishing documents and serving published pages (`docs/sync.md`,
  section 8.4). Published pages are served without scripts, from the origin
  configured for publications when one is set.
  """

  use RefmdWeb, :controller

  alias Refmd.Sync.Publications

  def publish(conn, %{"request" => request, "title" => title, "markdown" => markdown} = params)
      when is_binary(request) and is_binary(title) and is_binary(markdown) do
    options = [
      listed: params["listed"] == true,
      language: params["language"],
      theme: params["theme"]
    ]

    with {:ok, request} <- Base.decode64(request),
         {:ok, slug} <- Publications.publish(request, title, markdown, options) do
      json(conn, %{slug: slug, url: public_url(slug)})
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

    with {:ok, <<_::128>> = workspace} <- Base.url_decode64(workspace, padding: false),
         {:ok, <<_::128>> = resource} <- Base.url_decode64(resource, padding: false),
         {:ok, publication} <- Publications.status(workspace, resource, account) do
      json(conn, %{url: public_url(publication.slug), listed: publication.listed})
    else
      {:error, :not_found} -> failure(conn, {:error, :not_found})
      _ -> failure(conn, :invalid)
    end
  end

  def status(conn, _params), do: failure(conn, :invalid)

  def withdraw(conn, %{"request" => request}) when is_binary(request) do
    with {:ok, request} <- Base.decode64(request),
         {:ok, _} <- wrap(Publications.withdraw(request)) do
      send_resp(conn, 204, "")
    else
      error -> failure(conn, error)
    end
  end

  def withdraw(conn, _params), do: failure(conn, :invalid)

  def show(conn, %{"slug" => slug}) do
    with true <- publication_host?(conn),
         {:ok, %{} = publication} <- Publications.get(slug) do
      conn
      |> put_resp_header(
        "content-security-policy",
        "default-src 'none'; img-src data: https:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
      )
      |> put_resp_header("x-content-type-options", "nosniff")
      |> put_resp_header("referrer-policy", "no-referrer")
      |> robots(publication)
      |> put_resp_content_type("text/html")
      |> send_resp(200, page(publication))
    else
      _ -> not_published(conn)
    end
  end

  # A complete page in the visitor's language, under the same policy as
  # published pages, without links into the client's origin.
  defp not_published(conn) do
    locale = Gettext.get_locale(RefmdWeb.Gettext)
    message = gettext("This page is not published.")
    escape = &(&1 |> Phoenix.HTML.html_escape() |> Phoenix.HTML.safe_to_string())

    conn
    |> put_resp_header(
      "content-security-policy",
      "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    )
    |> put_resp_header("x-content-type-options", "nosniff")
    |> put_resp_header("referrer-policy", "no-referrer")
    |> put_resp_content_type("text/html")
    |> send_resp(404, """
    <!doctype html>
    <html lang="#{escape.(locale)}">
    <head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
    <title>#{escape.(message)}</title>
    <style>body { max-width: 46rem; margin: 4rem auto; padding: 0 1rem; font: 16px/1.6 system-ui, sans-serif; }
    @media (prefers-color-scheme: dark) { body { background: #0d1117; color: #f0f6fc; } }</style>
    </head>
    <body><p>#{escape.(message)}</p></body>
    </html>
    """)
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

  @default_light %{
    "bg" => "#ffffff",
    "fg" => "#1f2328",
    "muted" => "#59636e",
    "accent" => "#0969da",
    "border" => "#d0d7de",
    "surface" => "#f6f8fa",
    "code_bg" => "#f6f8fa",
    "code_fg" => "#1f2328",
    "quote_border" => "#0969da"
  }

  @default_dark %{
    "bg" => "#0d1117",
    "fg" => "#e6edf3",
    "muted" => "#8b949e",
    "accent" => "#58a6ff",
    "border" => "#30363d",
    "surface" => "#161b22",
    "code_bg" => "#161b22",
    "code_fg" => "#e6edf3",
    "quote_border" => "#58a6ff"
  }

  defp page(publication) do
    escape = &(&1 |> Phoenix.HTML.html_escape() |> Phoenix.HTML.safe_to_string())
    title = escape.(publication.title)
    language = escape.(Publications.language(publication.language) || "und")
    url = escape.(public_url(publication.slug))

    robots =
      if publication.listed,
        do: "",
        else: ~s(<meta name="robots" content="noindex, nofollow">\n)

    description_meta =
      case publication.description do
        desc when is_binary(desc) and desc != "" ->
          escaped = escape.(desc)

          """
          <meta name="description" content="#{escaped}">
          <meta property="og:description" content="#{escaped}">
          """

        _ ->
          ""
      end

    toc_items = normalize_toc(publication.toc)
    has_toc = length(toc_items) >= 2
    toc_links = render_toc_links(toc_items, escape)
    toc_label = escape.(gettext("Contents"))

    updated_block = render_updated_time(publication.updated_at, escape)
    body_starts_with_h1 = Regex.match?(~r/\A\s*<h1[\s>]/i, publication.html)

    header_html =
      cond do
        not body_starts_with_h1 and title != "" ->
          """
          <header class="doc-header">
            <h1 class="doc-title">#{title}</h1>
            #{updated_block}
          </header>
          """

        updated_block != "" ->
          """
          <div class="doc-meta-bar">#{updated_block}</div>
          """

        true ->
          ""
      end

    mobile_toc =
      if has_toc do
        """
        <details class="toc-mobile">
          <summary>#{toc_label}</summary>
          <nav aria-label="#{toc_label}"><ol class="toc-list">#{toc_links}</ol></nav>
        </details>
        """
      else
        ""
      end

    desktop_toc =
      if has_toc do
        """
        <aside class="toc-sidebar" aria-label="#{toc_label}">
          <div class="toc-sticky">
            <div class="toc-heading">#{toc_label}</div>
            <nav><ol class="toc-list">#{toc_links}</ol></nav>
          </div>
        </aside>
        """
      else
        ""
      end

    theme_css = build_theme_css(publication.theme)

    """
    <!doctype html>
    <html lang="#{language}">
    <head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    #{robots}<title>#{title}</title>
    #{description_meta}<meta property="og:type" content="article">
    <meta property="og:title" content="#{title}">
    <meta property="og:url" content="#{url}">
    <meta name="twitter:card" content="summary">
    <style>
    #{theme_css}
    #{base_css()}
    </style>
    </head>
    <body>
    <div class="page-shell#{if has_toc, do: " has-toc", else: ""}">
      <main class="doc-main">
        #{header_html}
        #{mobile_toc}
        <article class="prose">
        #{publication.html}
        </article>
      </main>
      #{desktop_toc}
    </div>
    </body>
    </html>
    """
  end

  defp normalize_toc(toc) when is_list(toc) do
    Enum.flat_map(toc, fn
      %{"level" => level, "id" => id, "text" => text}
      when is_integer(level) and is_binary(id) and is_binary(text) ->
        [{level, id, text}]

      _ ->
        []
    end)
  end

  defp normalize_toc(_), do: []

  defp render_toc_links(items, escape) do
    min_level = items |> Enum.map(&elem(&1, 0)) |> Enum.min(fn -> 1 end)

    items
    |> Enum.map(fn {level, id, text} ->
      depth = max(0, min(3, level - min_level))
      ~s(<li class="toc-d#{depth}"><a href="##{escape.(id)}">#{escape.(text)}</a></li>)
    end)
    |> Enum.join("\n")
  end

  defp render_updated_time(%DateTime{} = dt, escape) do
    iso = DateTime.to_iso8601(dt)
    date = Calendar.strftime(dt, "%Y-%m-%d")
    label = escape.(gettext("Updated"))
    ~s(<time class="doc-updated" datetime="#{escape.(iso)}">#{label} #{date}</time>)
  end

  defp render_updated_time(%NaiveDateTime{} = dt, escape) do
    iso = NaiveDateTime.to_iso8601(dt)
    date = Calendar.strftime(dt, "%Y-%m-%d")
    label = escape.(gettext("Updated"))
    ~s(<time class="doc-updated" datetime="#{escape.(iso)}">#{label} #{date}</time>)
  end

  defp render_updated_time(_, _escape), do: ""

  defp build_theme_css(theme) do
    theme = Publications.sanitize_theme(theme) || %{}
    mode = Map.get(theme, "mode", "system")
    light = Map.merge(@default_light, Map.get(theme, "light", %{}))
    dark = Map.merge(@default_dark, Map.get(theme, "dark", %{}))

    font_sans =
      case theme["font_sans"] do
        nil ->
          ~s(system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif)

        font ->
          ~s("#{font}", system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif)
      end

    font_mono =
      case theme["font_mono"] do
        nil -> ~s(ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace)
        font -> ~s("#{font}", ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace)
      end

    font_vars = """
      --font-sans: #{font_sans};
      --font-mono: #{font_mono};
    """

    case mode do
      "light" ->
        """
        :root {
          color-scheme: light;
        #{font_vars}#{palette_vars(light, :light)}
        }
        """

      "dark" ->
        """
        :root {
          color-scheme: dark;
        #{font_vars}#{palette_vars(dark, :dark)}
        }
        """

      _ ->
        """
        :root {
          color-scheme: light dark;
        #{font_vars}#{palette_vars(light, :light)}
        }
        @media (prefers-color-scheme: dark) {
          :root {
        #{palette_vars(dark, :dark)}
          }
        }
        """
    end
  end

  defp palette_vars(p, tone) do
    hl =
      case tone do
        :dark ->
          """
            --hl-comment: #8b949e;
            --hl-keyword: #ff7b72;
            --hl-string: #a5d6ff;
            --hl-constant: #79c0ff;
            --hl-entity: #d2a8ff;
            --hl-variable: #ffa657;
            --hl-support: #79c0ff;
            --hl-meta: #c9d1d9;
          """

        :light ->
          """
            --hl-comment: #6e7781;
            --hl-keyword: #cf222e;
            --hl-string: #0a3069;
            --hl-constant: #0550ae;
            --hl-entity: #8250df;
            --hl-variable: #953800;
            --hl-support: #0550ae;
            --hl-meta: #24292f;
          """
      end

    """
      --bg: #{p["bg"]};
      --fg: #{p["fg"]};
      --muted: #{p["muted"]};
      --accent: #{p["accent"]};
      --border: #{p["border"]};
      --surface: #{p["surface"]};
      --code-bg: #{p["code_bg"]};
      --code-fg: #{p["code_fg"]};
      --quote-border: #{p["quote_border"]};
    #{hl}
    """
  end

  defp base_css do
    """
    *, *::before, *::after { box-sizing: border-box; }
    html { scroll-behavior: smooth; -webkit-text-size-adjust: 100%; }
    body {
      margin: 0;
      background: var(--bg);
      color: var(--fg);
      font-family: var(--font-sans);
      font-size: 16px;
      line-height: 1.75;
      text-rendering: optimizeLegibility;
      -webkit-font-smoothing: antialiased;
    }
    .page-shell {
      max-width: 48rem;
      margin: 0 auto;
      padding: 2.5rem 1.5rem 5rem;
    }
    .page-shell.has-toc {
      max-width: 68rem;
      display: grid;
      grid-template-columns: minmax(0, 48rem);
      justify-content: center;
      gap: 3rem;
    }
    .doc-main { min-width: 0; }
    .doc-header {
      margin-bottom: 2rem;
      padding-bottom: 1.25rem;
      border-bottom: 1px solid var(--border);
    }
    .doc-title {
      margin: 0 0 0.5rem;
      font-size: 2.125rem;
      line-height: 1.25;
      letter-spacing: -0.02em;
      font-weight: 700;
    }
    .doc-meta-bar {
      margin-bottom: 0.75rem;
    }
    .doc-updated {
      display: inline-block;
      font-size: 0.85rem;
      color: var(--muted);
    }
    .toc-sidebar { display: none; }
    .toc-mobile {
      margin: 0 0 1.75rem;
      padding: 0.75rem 1rem;
      background: var(--surface);
      border: 1px solid var(--border);
      border-radius: 8px;
      font-size: 0.9rem;
    }
    .toc-mobile summary {
      cursor: pointer;
      font-weight: 600;
      color: var(--fg);
      user-select: none;
    }
    .toc-mobile .toc-list { margin-top: 0.6rem; }
    .toc-heading {
      font-size: 0.75rem;
      font-weight: 600;
      text-transform: uppercase;
      letter-spacing: 0.06em;
      color: var(--muted);
      margin-bottom: 0.65rem;
    }
    .toc-list {
      list-style: none;
      margin: 0;
      padding: 0;
      font-size: 0.85rem;
      line-height: 1.45;
    }
    .toc-list li { margin: 0.3rem 0; }
    .toc-list .toc-d1 { padding-left: 0.85rem; }
    .toc-list .toc-d2 { padding-left: 1.7rem; }
    .toc-list .toc-d3 { padding-left: 2.55rem; }
    .toc-list a {
      color: var(--muted);
      text-decoration: none;
      display: block;
      overflow: hidden;
      text-overflow: ellipsis;
    }
    .toc-list a:hover { color: var(--accent); }
    @media (min-width: 1080px) {
      .page-shell.has-toc {
        max-width: none;
        grid-template-columns: minmax(0, 1fr) minmax(0, 48rem) minmax(14rem, 1fr);
        gap: 2.5rem;
      }
      .page-shell.has-toc .doc-main {
        grid-column: 2;
      }
      .toc-mobile { display: none; }
      .toc-sidebar {
        grid-column: 3;
        display: block;
        position: sticky;
        top: 4rem;
        align-self: start;
        margin-top: 4.5rem;
        width: 14rem;
        max-height: calc(100vh - 6rem);
        overflow-y: auto;
        padding-left: 1rem;
        border-left: 1px solid var(--border);
      }
    }
    .prose > *:first-child { margin-top: 0; }
    .prose h1, .prose h2, .prose h3, .prose h4, .prose h5, .prose h6 {
      margin-top: 2rem;
      margin-bottom: 0.75rem;
      font-weight: 650;
      line-height: 1.3;
      letter-spacing: -0.015em;
      scroll-margin-top: 1.5rem;
      position: relative;
    }
    .prose h1 { font-size: 2rem; padding-bottom: 0.4rem; border-bottom: 1px solid var(--border); }
    .prose h2 { font-size: 1.5rem; padding-bottom: 0.3rem; border-bottom: 1px solid var(--border); }
    .prose h3 { font-size: 1.25rem; }
    .prose h4 { font-size: 1.05rem; }
    .prose h5, .prose h6 { font-size: 0.95rem; color: var(--muted); }
    .prose a {
      color: var(--accent);
      text-decoration: underline;
      text-underline-offset: 2px;
      text-decoration-thickness: 1px;
    }
    .prose a:hover { text-decoration-thickness: 2px; }
    .prose a.anchor {
      text-decoration: none;
      color: var(--muted);
      margin-right: 0.25rem;
    }
    .prose p { margin: 0 0 1.1rem; }
    .prose ul, .prose ol { margin: 0 0 1.1rem; padding-left: 1.65rem; }
    .prose li { margin: 0.25rem 0; }
    .prose li > p { margin-bottom: 0.45rem; }
    .prose input[type="checkbox"] {
      margin-right: 0.45rem;
      accent-color: var(--accent);
      vertical-align: middle;
    }
    .prose blockquote {
      margin: 1.25rem 0;
      padding: 0.65rem 1.1rem;
      border-left: 3px solid var(--quote-border);
      background: var(--surface);
      border-radius: 0 6px 6px 0;
      color: var(--muted);
    }
    .prose blockquote > :last-child { margin-bottom: 0; }
    .prose hr {
      border: 0;
      border-top: 1px solid var(--border);
      margin: 2rem 0;
    }
    .prose code {
      font-family: var(--font-mono);
      font-size: 0.875em;
      background: var(--code-bg);
      color: var(--code-fg);
      padding: 0.15em 0.38em;
      border-radius: 4px;
    }
    .prose pre {
      margin: 1.25rem 0;
      padding: 1rem 1.15rem;
      background: var(--code-bg);
      color: var(--code-fg);
      border: 1px solid var(--border);
      border-radius: 8px;
      overflow-x: auto;
      line-height: 1.55;
    }
    .prose pre code {
      background: transparent;
      padding: 0;
      border-radius: 0;
      font-size: 0.875rem;
    }
    .prose img {
      max-width: 100%;
      height: auto;
      border-radius: 6px;
      display: block;
      margin: 1.25rem auto;
    }
    .prose table {
      width: 100%;
      border-collapse: collapse;
      margin: 1.25rem 0;
      font-size: 0.94rem;
      display: block;
      overflow-x: auto;
    }
    .prose th, .prose td {
      border: 1px solid var(--border);
      padding: 0.5rem 0.75rem;
      text-align: left;
    }
    .prose th {
      background: var(--surface);
      font-weight: 600;
    }
    .prose .footnotes {
      margin-top: 2.5rem;
      padding-top: 1rem;
      border-top: 1px solid var(--border);
      font-size: 0.88rem;
      color: var(--muted);
    }
    .hl-comment { color: var(--hl-comment); font-style: italic; }
    .hl-keyword, .hl-storage { color: var(--hl-keyword); }
    .hl-string { color: var(--hl-string); }
    .hl-constant { color: var(--hl-constant); }
    .hl-entity { color: var(--hl-entity); }
    .hl-variable { color: var(--hl-variable); }
    .hl-support { color: var(--hl-support); }
    .hl-meta { color: var(--hl-meta); }
    @media print {
      body { background: #ffffff !important; color: #000000 !important; font-size: 11pt; }
      .page-shell, .page-shell.has-toc { display: block; max-width: none; padding: 0; }
      .toc-sidebar, .toc-mobile { display: none !important; }
      .prose pre { border: 1px solid #cccccc; white-space: pre-wrap; word-break: break-word; }
      .prose a { color: inherit; text-decoration: none; }
    }
    """
  end

  defp public_url(slug) do
    base = Application.get_env(:refmd, :publication_url) || RefmdWeb.Endpoint.url()
    base <> "/p/" <> slug
  end

  defp wrap({:ok, value}), do: {:ok, value}
  defp wrap(:ok), do: {:ok, nil}
  defp wrap(error), do: error

  defp failure(conn, {:error, reason})
       when reason in [:forbidden, :expired, :invalid_signer, :replayed, :deleted],
       do: conn |> put_status(403) |> json(%{error: to_string(reason)})

  defp failure(conn, {:error, :not_found}),
    do: conn |> put_status(404) |> json(%{error: "not_found"})

  defp failure(conn, {:error, :too_large}),
    do: conn |> put_status(413) |> json(%{error: "too_large"})

  defp failure(conn, _), do: conn |> put_status(400) |> json(%{error: "invalid"})
end
