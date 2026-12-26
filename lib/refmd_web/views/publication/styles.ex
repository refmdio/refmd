defmodule RefmdWeb.Views.Publication.Styles do
  @moduledoc false

  alias Refmd.Publishing
  alias RefmdWeb.PublicationTheme

  def build_theme_css(theme) do
    theme = Publishing.sanitize_theme(theme) || %{}
    mode = Map.get(theme, "mode", "system")
    light = Map.merge(PublicationTheme.default_light(), Map.get(theme, "light", %{}))
    dark = Map.merge(PublicationTheme.default_dark(), Map.get(theme, "dark", %{}))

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

  def base_css do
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
    .prose .markdown-alert {
      margin: 1.25rem 0;
      padding: 0.75rem 1.1rem;
      border-left: 4px solid var(--accent);
      background: var(--surface);
      border-radius: 0 8px 8px 0;
      color: var(--fg);
    }
    .prose .markdown-alert > :last-child { margin-bottom: 0; }
    .prose .markdown-alert-title {
      font-weight: 600;
      margin: 0 0 0.4rem;
      color: var(--accent);
    }
    .prose .markdown-alert-tip { border-left-color: #16a34a; }
    .prose .markdown-alert-tip .markdown-alert-title { color: #16a34a; }
    .prose .markdown-alert-important { border-left-color: #7c3aed; }
    .prose .markdown-alert-important .markdown-alert-title { color: #7c3aed; }
    .prose .markdown-alert-warning { border-left-color: #d97706; }
    .prose .markdown-alert-warning .markdown-alert-title { color: #d97706; }
    .prose .markdown-alert-caution { border-left-color: #dc2626; }
    .prose .markdown-alert-caution .markdown-alert-title { color: #dc2626; }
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
    .skip-link {
      position: absolute;
      left: -9999px;
      top: 0.75rem;
      z-index: 100;
      padding: 0.5rem 0.9rem;
      background: var(--accent);
      color: #ffffff;
      border-radius: 6px;
      font-weight: 600;
      text-decoration: none;
    }
    .skip-link:focus {
      left: 0.75rem;
    }
    a:focus-visible, summary:focus-visible, main:focus-visible {
      outline: 2px solid var(--accent);
      outline-offset: 2px;
    }
    @media print {
      body { background: #ffffff !important; color: #000000 !important; font-size: 11pt; }
      .page-shell, .page-shell.has-toc { display: block; max-width: none; padding: 0; }
      .toc-sidebar, .toc-mobile { display: none !important; }
      .prose pre { border: 1px solid #cccccc; white-space: pre-wrap; word-break: break-word; }
      .prose a { color: inherit; text-decoration: none; }
    }
    """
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
end
