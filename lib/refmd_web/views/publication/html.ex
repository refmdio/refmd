defmodule RefmdWeb.Views.Publication.HTML do
  @moduledoc """
  HTML and stylesheet rendering for published documents and the 404
  not-published page (`docs/sync.md`, section 8.4).
  """

  use Gettext, backend: Refmd.Gettext

  alias Refmd.Publishing
  alias RefmdWeb.Views.Publication.{OG, Styles}

  @doc "Renders the 404 page in the visitor's locale."
  def not_published_page do
    locale = RefmdWeb.Plugs.Locale.html_lang(Gettext.get_locale(Refmd.Gettext))
    message = gettext("This page is not published.")

    """
    <!doctype html>
    <html lang="#{escape(locale)}">
    <head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
    <title>#{escape(message)}</title>
    <style>body { max-width: 46rem; margin: 4rem auto; padding: 0 1rem; font: 16px/1.6 system-ui, sans-serif; }
    @media (prefers-color-scheme: dark) { body { background: #0d1117; color: #f0f6fc; } }</style>
    </head>
    <body><main><p>#{escape(message)}</p></main></body>
    </html>
    """
  end

  @doc "Renders a complete standalone HTML page for `publication` at `public_url`."
  def page(publication, public_url) do
    language = escape(Publishing.language(publication.language) || "und")

    """
    <!doctype html>
    <html lang="#{language}">
    #{head_tags(publication, public_url)}#{body_markup(publication, escape(publication.title))}</html>
    """
  end

  @doc "Renders a standalone accessible index page for a folder/site publication group."
  def site_index_page(site_slug, publications, base_url) do
    title = escape(site_slug)
    site_url = escape("#{base_url}/p/site/#{site_slug}")
    feed_url = escape("#{base_url}/p/site/#{site_slug}/feed.xml")
    skip_label = escape(gettext("Skip to content"))
    listed? = Enum.any?(publications, & &1.listed)

    robots =
      if listed?, do: "", else: ~s(<meta name="robots" content="noindex, nofollow">\n)

    items_html =
      Enum.map_join(publications, "\n", fn pub ->
        href = escape("#{base_url}/p/#{pub.slug}")

        desc =
          if is_binary(pub.description) and pub.description != "" do
            ~s(<p class="site-item-desc">#{escape(pub.description)}</p>)
          else
            ""
          end

        updated = render_updated_time(pub.updated_at)

        """
        <li class="site-item">
          <a class="site-item-link" href="#{href}">#{escape(pub.title)}</a>
          #{updated}
          #{desc}
        </li>
        """
      end)

    theme_css =
      case publications do
        [first | _] -> Styles.build_theme_css(first.theme)
        _ -> Styles.build_theme_css(nil)
      end

    """
    <!doctype html>
    <html lang="und">
    <head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    #{robots}<title>#{title}</title>
    <link rel="canonical" href="#{site_url}">
    <link rel="alternate" type="application/rss+xml" title="#{title} RSS" href="#{feed_url}">
    <style>
    #{theme_css}
    #{Styles.base_css()}
    .site-list { list-style: none; padding: 0; margin: 1.5rem 0 0; display: grid; gap: 1rem; }
    .site-item { padding: 1rem 1.15rem; border: 1px solid var(--border); border-radius: 8px; background: var(--surface); }
    .site-item-link { font-size: 1.12rem; font-weight: 600; color: var(--fg); text-decoration: none; display: block; margin-bottom: 0.25rem; }
    .site-item-link:hover { color: var(--accent); text-decoration: underline; }
    .site-item-desc { margin: 0.45rem 0 0; color: var(--muted); font-size: 0.94rem; }
    .site-feed-link { display: inline-block; margin-top: 0.5rem; font-size: 0.88rem; color: var(--accent); }
    </style>
    </head>
    <body>
    <a class="skip-link" href="#main-content">#{skip_label}</a>
    <div class="page-shell">
      <main id="main-content" class="doc-main" tabindex="-1">
        <header class="doc-header">
          <h1 class="doc-title">#{title}</h1>
          <a class="site-feed-link" href="#{feed_url}">RSS Feed</a>
        </header>
        <nav aria-label="#{title}">
          <ul class="site-list">
            #{items_html}
          </ul>
        </nav>
      </main>
    </div>
    </body>
    </html>
    """
  end

  @doc "Renders an RSS 2.0 XML feed for `publications`."
  def rss_feed(channel_title, channel_url, publications, base_url) do
    items =
      Enum.map_join(publications, "\n", fn pub ->
        link = escape("#{base_url}/p/#{pub.slug}")
        desc = escape(pub.description || "")
        pub_date = rfc2822_time(pub.updated_at)

        """
          <item>
            <title>#{escape(pub.title)}</title>
            <link>#{link}</link>
            <guid isPermaLink="true">#{link}</guid>
            <description>#{desc}</description>
            #{if pub_date != "", do: "<pubDate>#{escape(pub_date)}</pubDate>", else: ""}
          </item>
        """
      end)

    """
    <?xml version="1.0" encoding="UTF-8"?>
    <rss version="2.0">
    <channel>
      <title>#{escape(channel_title)}</title>
      <link>#{escape(channel_url)}</link>
      <description>#{escape(channel_title)}</description>
    #{items}</channel>
    </rss>
    """
  end

  @doc "Renders a standard `/sitemap.xml` for search-engine-listed publications."
  def sitemap_xml(publications, base_url) do
    page_urls =
      Enum.map(publications, fn pub ->
        lastmod =
          case pub.updated_at do
            %mod{} = dt when mod in [DateTime, NaiveDateTime] ->
              "<lastmod>#{escape(mod.to_iso8601(dt))}</lastmod>"

            _ ->
              ""
          end

        "  <url><loc>#{escape("#{base_url}/p/#{pub.slug}")}</loc>#{lastmod}</url>"
      end)

    site_urls =
      publications
      |> Enum.map(& &1.site_slug)
      |> Enum.filter(&(is_binary(&1) and &1 != ""))
      |> Enum.uniq()
      |> Enum.map(fn site_slug ->
        "  <url><loc>#{escape("#{base_url}/p/site/#{site_slug}")}</loc></url>"
      end)

    """
    <?xml version="1.0" encoding="UTF-8"?>
    <urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
    #{Enum.join(page_urls ++ site_urls, "\n")}
    </urlset>
    """
  end

  defp head_tags(publication, public_url) do
    title = escape(publication.title)
    url = escape(public_url)

    robots =
      if publication.listed,
        do: "",
        else: ~s(<meta name="robots" content="noindex, nofollow">\n)

    {description_meta, twitter_description_meta} = description_meta_tags(publication.description)
    {og_width, og_height} = OG.dimensions()
    og_image_url = og_image_url(publication.updated_at, public_url)
    og_locale_meta = og_locale_meta(publication.language)
    modified_time_meta = modified_time_meta(publication.updated_at)
    feed_link = feed_link_tag(publication, public_url, title)
    theme_css = Styles.build_theme_css(publication.theme)

    """
    <head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    #{robots}<title>#{title}</title>
    <link rel="canonical" href="#{url}">
    #{feed_link}#{description_meta}<meta property="og:site_name" content="RefMD">
    <meta property="og:type" content="article">
    <meta property="og:title" content="#{title}">
    <meta property="og:url" content="#{url}">
    #{og_locale_meta}#{modified_time_meta}<meta property="og:image" content="#{og_image_url}">
    <meta property="og:image:type" content="image/png">
    <meta property="og:image:width" content="#{og_width}">
    <meta property="og:image:height" content="#{og_height}">
    <meta property="og:image:alt" content="#{title}">
    <meta name="twitter:card" content="summary_large_image">
    <meta name="twitter:title" content="#{title}">
    #{twitter_description_meta}<meta name="twitter:image" content="#{og_image_url}">
    <meta name="twitter:image:alt" content="#{title}">
    <style>
    #{theme_css}
    #{Styles.base_css()}
    </style>
    </head>
    """
  end

  defp body_markup(publication, title) do
    toc_items = normalize_toc(publication.toc)
    has_toc = length(toc_items) >= 2
    toc_links = render_toc_links(toc_items)
    toc_label = escape(gettext("Contents"))
    header = header_html(publication, title)
    mobile_toc = if has_toc, do: mobile_toc_html(toc_label, toc_links), else: ""
    desktop_toc = if has_toc, do: desktop_toc_html(toc_label, toc_links), else: ""
    skip_label = escape(gettext("Skip to content"))

    """
    <body>
    <a class="skip-link" href="#main-content">#{skip_label}</a>
    <div class="page-shell#{if has_toc, do: " has-toc", else: ""}">
      <main id="main-content" class="doc-main" tabindex="-1">
        #{header}
        #{mobile_toc}
        <article class="prose">
        #{publication.html}
        </article>
      </main>
      #{desktop_toc}
    </div>
    </body>
    """
  end

  defp description_meta_tags(desc) when is_binary(desc) and desc != "" do
    escaped = escape(desc)

    {"""
     <meta name="description" content="#{escaped}">
     <meta property="og:description" content="#{escaped}">
     """, ~s(<meta name="twitter:description" content="#{escaped}">\n)}
  end

  defp description_meta_tags(_), do: {"", ""}

  defp og_image_url(%DateTime{} = dt, public_url) do
    escape("#{public_url}/og.png?v=#{DateTime.to_unix(dt)}")
  end

  defp og_image_url(%NaiveDateTime{} = dt, public_url) do
    unix = dt |> DateTime.from_naive!("Etc/UTC") |> DateTime.to_unix()
    escape("#{public_url}/og.png?v=#{unix}")
  end

  defp og_image_url(_, public_url), do: escape("#{public_url}/og.png")

  defp og_locale_meta(language) do
    case og_locale(Publishing.language(language)) do
      nil -> ""
      locale -> ~s(<meta property="og:locale" content="#{escape(locale)}">\n)
    end
  end

  defp modified_time_meta(%mod{} = dt) when mod in [DateTime, NaiveDateTime] do
    ~s(<meta property="article:modified_time" content="#{escape(mod.to_iso8601(dt))}">\n)
  end

  defp modified_time_meta(_), do: ""

  defp feed_link_tag(publication, public_url, title) do
    if is_binary(publication.site_slug) and publication.site_slug != "" do
      site_feed =
        escape(
          String.replace_trailing(public_url, "/p/" <> publication.slug, "") <>
            "/p/site/" <> publication.site_slug <> "/feed.xml"
        )

      ~s(<link rel="alternate" type="application/rss+xml" title="#{title} RSS" href="#{site_feed}">\n)
    else
      ~s(<link rel="alternate" type="application/rss+xml" title="#{title} RSS" href="#{escape(public_url)}/feed.xml">\n)
    end
  end

  defp header_html(publication, title) do
    updated_block = render_updated_time(publication.updated_at)
    body_starts_with_h1 = Regex.match?(~r/\A\s*<h1[\s>]/i, publication.html)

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
  end

  defp mobile_toc_html(toc_label, toc_links) do
    """
    <details class="toc-mobile">
      <summary>#{toc_label}</summary>
      <nav aria-label="#{toc_label}"><ol class="toc-list">#{toc_links}</ol></nav>
    </details>
    """
  end

  defp desktop_toc_html(toc_label, toc_links) do
    """
    <aside class="toc-sidebar" aria-label="#{toc_label}">
      <div class="toc-sticky">
        <div class="toc-heading">#{toc_label}</div>
        <nav><ol class="toc-list">#{toc_links}</ol></nav>
      </div>
    </aside>
    """
  end

  defp rfc2822_time(%DateTime{} = dt) do
    Calendar.strftime(dt, "%a, %d %b %Y %H:%M:%S +0000")
  end

  defp rfc2822_time(%NaiveDateTime{} = dt) do
    Calendar.strftime(dt, "%a, %d %b %Y %H:%M:%S +0000")
  end

  defp rfc2822_time(_), do: ""

  defp escape(value), do: value |> Phoenix.HTML.html_escape() |> Phoenix.HTML.safe_to_string()

  defp og_locale(nil), do: nil
  defp og_locale("ja"), do: "ja_JP"
  defp og_locale("en"), do: "en_US"
  defp og_locale("de"), do: "de_DE"
  defp og_locale("fr"), do: "fr_FR"
  defp og_locale("ko"), do: "ko_KR"
  defp og_locale("zh-CN"), do: "zh_CN"
  defp og_locale("zh_CN"), do: "zh_CN"

  defp og_locale(tag) when is_binary(tag) do
    case String.split(tag, "-", parts: 2) do
      [lang, region] -> "#{String.downcase(lang)}_#{String.upcase(region)}"
      [lang] -> String.downcase(lang)
    end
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

  defp render_toc_links(items) do
    min_level = items |> Enum.map(&elem(&1, 0)) |> Enum.min(fn -> 1 end)

    items
    |> Enum.map(fn {level, id, text} ->
      depth = max(0, min(3, level - min_level))
      ~s(<li class="toc-d#{depth}"><a href="##{escape(id)}">#{escape(text)}</a></li>)
    end)
    |> Enum.join("\n")
  end

  defp render_updated_time(%mod{} = dt) when mod in [DateTime, NaiveDateTime] do
    iso = mod.to_iso8601(dt)
    date = Calendar.strftime(dt, "%Y-%m-%d")
    label = escape(gettext("Updated"))
    ~s(<time class="doc-updated" datetime="#{escape(iso)}">#{label} #{date}</time>)
  end

  defp render_updated_time(_), do: ""
end
