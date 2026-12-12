defmodule RefmdWeb.PublicationOG do
  @moduledoc """
  Generates 1200x630 Open Graph preview card PNGs for published documents,
  styled with the publication's theme palette and bundled Latin/CJK fonts.
  """

  alias Refmd.Protocol
  alias Refmd.Sync.Publications

  @width 1200
  @height 630

  @default_light %{
    "bg" => "#ffffff",
    "fg" => "#1f2328",
    "muted" => "#59636e",
    "accent" => "#0969da",
    "border" => "#d0d7de",
    "surface" => "#f6f8fa"
  }

  @default_dark %{
    "bg" => "#0d1117",
    "fg" => "#e6edf3",
    "muted" => "#8b949e",
    "accent" => "#58a6ff",
    "border" => "#30363d",
    "surface" => "#161b22"
  }

  @doc "Standard Open Graph card dimensions."
  def dimensions, do: {@width, @height}

  @doc "Returns a deterministic strong ETag for a publication's OG card."
  def etag(publication, public_url) do
    updated =
      case publication.updated_at do
        %mod{} = dt when mod in [DateTime, NaiveDateTime] -> mod.to_iso8601(dt)
        _ -> ""
      end

    payload =
      :erlang.term_to_binary({
        "v1",
        publication.slug,
        publication.title,
        publication.description,
        publication.theme,
        updated,
        public_url
      })

    digest = :crypto.hash(:sha256, payload) |> Base.encode16(case: :lower) |> binary_part(0, 24)
    ~s("og-#{digest}")
  end

  @doc "Renders a 1200x630 PNG binary for `publication`."
  @spec render_png(map(), String.t()) :: {:ok, binary()} | {:error, String.t()}
  def render_png(publication, public_url) do
    svg = render_svg(publication, public_url)
    fonts_dir = Application.app_dir(:refmd, "priv/static/fonts")
    Protocol.render_svg_to_png(svg, fonts_dir)
  end

  @doc "Builds the 1200x630 SVG markup for `publication`."
  @spec render_svg(map(), String.t()) :: String.t()
  def render_svg(publication, public_url) do
    palette = resolve_palette(publication.theme)
    title_text = sanitize_text(publication.title)
    title_text = if title_text == "", do: "RefMD", else: title_text
    desc_text = sanitize_text(publication.description)

    title_lines = wrap_text(title_text, 34.0, 3)
    max_desc_lines = if length(title_lines) >= 3, do: 2, else: 3
    desc_lines = if desc_text != "", do: wrap_text(desc_text, 64.0, max_desc_lines), else: []

    title_start_y = if desc_lines == [], do: 255, else: 222
    title_line_height = 68

    title_svg =
      title_lines
      |> Enum.with_index()
      |> Enum.map_join("\n", fn {line, idx} ->
        y = title_start_y + idx * title_line_height

        ~s(  <text x="88" y="#{y}" font-family="IBM Plex Sans, Noto Sans JP, sans-serif" font-size="52" font-weight="600" fill="#{palette["fg"]}">#{escape_xml(line)}</text>)
      end)

    desc_start_y = title_start_y + length(title_lines) * title_line_height + 24
    desc_line_height = 40

    desc_svg =
      desc_lines
      |> Enum.with_index()
      |> Enum.map_join("\n", fn {line, idx} ->
        y = desc_start_y + idx * desc_line_height

        ~s(  <text x="88" y="#{y}" font-family="IBM Plex Sans, Noto Sans JP, sans-serif" font-size="26" font-weight="400" fill="#{palette["muted"]}">#{escape_xml(line)}</text>)
      end)

    host =
      case URI.parse(public_url) do
        %URI{host: h} when is_binary(h) and h != "" -> h
        _ -> "RefMD"
      end

    date_text =
      case publication.updated_at do
        %mod{} = dt when mod in [DateTime, NaiveDateTime] -> Calendar.strftime(dt, "%Y-%m-%d")
        _ -> ""
      end

    date_svg =
      if date_text != "" do
        ~s(  <text x="88" y="556" font-family="IBM Plex Sans, Noto Sans JP, sans-serif" font-size="21" font-weight="400" fill="#{palette["muted"]}">#{escape_xml(date_text)}</text>)
      else
        ""
      end

    """
    <svg xmlns="http://www.w3.org/2000/svg" width="#{@width}" height="#{@height}" viewBox="0 0 #{@width} #{@height}">
      <defs>
        <clipPath id="card-clip">
          <rect x="32" y="32" width="#{@width - 64}" height="#{@height - 64}" rx="20"/>
        </clipPath>
      </defs>
      <rect width="#{@width}" height="#{@height}" fill="#{palette["bg"]}"/>
      <rect x="32" y="32" width="#{@width - 64}" height="#{@height - 64}" rx="20" fill="#{palette["surface"]}"/>
      <rect x="32" y="32" width="#{@width - 64}" height="8" fill="#{palette["accent"]}" clip-path="url(#card-clip)"/>
      <rect x="32" y="32" width="#{@width - 64}" height="#{@height - 64}" rx="20" fill="none" stroke="#{palette["border"]}" stroke-width="2"/>

      <rect x="88" y="88" width="34" height="34" rx="8" fill="#{palette["accent"]}"/>
      <rect x="97" y="98" width="16" height="3" rx="1.5" fill="#{palette["bg"]}"/>
      <rect x="97" y="105" width="12" height="3" rx="1.5" fill="#{palette["bg"]}"/>
      <rect x="97" y="112" width="14" height="3" rx="1.5" fill="#{palette["bg"]}"/>
      <text x="136" y="113" font-family="IBM Plex Sans, Noto Sans JP, sans-serif" font-size="24" font-weight="600" fill="#{palette["fg"]}">RefMD</text>

    #{title_svg}
    #{desc_svg}

      <line x1="88" y1="510" x2="1112" y2="510" stroke="#{palette["border"]}" stroke-width="1.5"/>
    #{date_svg}
      <text x="1112" y="556" text-anchor="end" font-family="IBM Plex Sans, Noto Sans JP, sans-serif" font-size="20" font-weight="500" fill="#{palette["accent"]}">#{escape_xml(host)}</text>
    </svg>
    """
  end

  defp resolve_palette(theme) do
    sanitized = Publications.sanitize_theme(theme) || %{}
    mode = Map.get(sanitized, "mode", "system")

    if mode == "dark" do
      Map.merge(@default_dark, Map.get(sanitized, "dark", %{}))
    else
      Map.merge(@default_light, Map.get(sanitized, "light", %{}))
    end
  end

  defp sanitize_text(nil), do: ""

  defp sanitize_text(text) when is_binary(text) do
    text
    |> String.replace(~r/[\x00-\x1F\x7F]+/u, " ")
    |> String.replace(~r/\s+/u, " ")
    |> String.trim()
  end

  defp sanitize_text(_), do: ""

  defp escape_xml(text) do
    text
    |> String.replace("&", "&amp;")
    |> String.replace("<", "&lt;")
    |> String.replace(">", "&gt;")
    |> String.replace("\"", "&quot;")
    |> String.replace("'", "&apos;")
  end

  @doc false
  def wrap_text(text, max_units, max_lines) do
    graphemes = String.graphemes(text)
    do_wrap(graphemes, max_units, max_lines, [], "", 0.0)
  end

  defp do_wrap([], _max_units, _max_lines, acc, current, _width) do
    lines = if String.trim(current) == "", do: acc, else: [String.trim_trailing(current) | acc]
    Enum.reverse(lines)
  end

  defp do_wrap(rest, max_units, max_lines, acc, current, width) do
    if length(acc) == max_lines - 1 do
      final = truncate_line(current <> Enum.join(rest), max_units)
      Enum.reverse([final | acc])
    else
      [g | tail] = rest
      gw = grapheme_width(g)

      cond do
        current == "" and g == " " ->
          do_wrap(tail, max_units, max_lines, acc, "", 0.0)

        width + gw <= max_units ->
          do_wrap(tail, max_units, max_lines, acc, current <> g, width + gw)

        true ->
          case split_at_last_space(current) do
            {before_space, after_space} when before_space != "" ->
              next_current = after_space <> g
              next_width = string_width(next_current)
              do_wrap(tail, max_units, max_lines, [before_space | acc], next_current, next_width)

            _ ->
              line = String.trim_trailing(current)
              next_current = if g == " ", do: "", else: g
              next_width = if g == " ", do: 0.0, else: gw
              do_wrap(tail, max_units, max_lines, [line | acc], next_current, next_width)
          end
      end
    end
  end

  defp split_at_last_space(str) do
    case :binary.matches(str, " ") do
      [] ->
        :none

      matches ->
        {pos, 1} = List.last(matches)
        # Only wrap at spaces if it leaves a reasonably full line.
        if pos >= div(byte_size(str), 3) do
          before = binary_part(str, 0, pos) |> String.trim_trailing()
          after_part = binary_part(str, pos + 1, byte_size(str) - pos - 1)
          {before, after_part}
        else
          :none
        end
    end
  end

  defp truncate_line(text, max_units) do
    if string_width(text) <= max_units do
      String.trim(text)
    else
      limit = max_units - 1.2

      {kept, _} =
        text
        |> String.graphemes()
        |> Enum.reduce_while({"", 0.0}, fn g, {buf, w} ->
          gw = grapheme_width(g)

          if w + gw <= limit do
            {:cont, {buf <> g, w + gw}}
          else
            {:halt, {buf, w}}
          end
        end)

      String.trim_trailing(kept) <> "…"
    end
  end

  defp string_width(str) do
    str
    |> String.graphemes()
    |> Enum.reduce(0.0, fn g, acc -> acc + grapheme_width(g) end)
  end

  defp grapheme_width(g) do
    case String.to_charlist(g) do
      [cp | _] when cp >= 0x1100 and cp <= 0x11FF -> 1.85
      [cp | _] when cp >= 0x2E80 and cp <= 0xA4CF -> 1.85
      [cp | _] when cp >= 0xAC00 and cp <= 0xD7AF -> 1.85
      [cp | _] when cp >= 0xF900 and cp <= 0xFAFF -> 1.85
      [cp | _] when cp >= 0xFE30 and cp <= 0xFE6F -> 1.85
      [cp | _] when cp >= 0xFF00 and cp <= 0xFF60 -> 1.85
      [cp | _] when cp >= 0x20000 and cp <= 0x2FA1F -> 1.85
      [cp | _] when cp in [?i, ?l, ?I, ?|, ?., ?,, ?:, ?;, ?!, ?', ?`] -> 0.55
      [cp | _] when cp in [?W, ?M, ?@, ?%] -> 1.35
      [cp | _] when cp >= ?A and cp <= ?Z -> 1.15
      [?\s] -> 0.55
      _ -> 1.0
    end
  end
end
