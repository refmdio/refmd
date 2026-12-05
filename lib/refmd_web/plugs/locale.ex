defmodule RefmdWeb.Plugs.Locale do
  @moduledoc """
  Chooses the interface language of server pages and emails among the
  languages that have translations in `priv/gettext` (requirements, section
  2.6): a `locale` query parameter, which is remembered in a cookie, then the
  cookie, then the browser's `accept-language`, then English. Adding a
  language is adding its translations (`mix gettext.merge priv/gettext
  --locale LANG`); tags match exactly (`pt-BR`) or by their primary language
  (`ja-JP` for `ja`).
  """

  @behaviour Plug

  import Plug.Conn

  @cookie "refmd_locale"

  @doc "The supported languages: those with translations, English first."
  def locales do
    known = Gettext.known_locales(RefmdWeb.Gettext)
    ["en" | Enum.sort(known -- ["en"])]
  end

  @impl true
  def init(opts), do: opts

  @impl true
  def call(conn, _opts) do
    conn = fetch_cookies(conn)

    {locale, conn} =
      case conn.query_params do
        %{"locale" => requested} when is_binary(requested) ->
          case supported(requested) do
            nil ->
              {conn.cookies[@cookie] |> supported() || accepted(conn) || "en", conn}

            locale ->
              {locale,
               put_resp_cookie(conn, @cookie, locale,
                 max_age: 365 * 24 * 60 * 60,
                 same_site: "Lax"
               )}
          end

        _ ->
          {conn.cookies[@cookie] |> supported() || accepted(conn) || "en", conn}
      end

    Gettext.put_locale(RefmdWeb.Gettext, locale)
    assign(conn, :locale, locale)
  end

  # A supported language for a tag: the exact tag (`pt_BR` for `pt-BR`), or
  # its primary language.
  defp supported(tag) when is_binary(tag) do
    locales = locales()
    normalized = String.replace(tag, "-", "_")
    primary = normalized |> String.split("_") |> hd() |> String.downcase()

    Enum.find(locales, &(String.downcase(&1) == String.downcase(normalized))) ||
      Enum.find(locales, &(&1 == primary))
  end

  defp supported(_), do: nil

  # The first supported language of accept-language, by quality.
  defp accepted(conn) do
    conn
    |> get_req_header("accept-language")
    |> Enum.flat_map(&String.split(&1, ","))
    |> Enum.map(fn part ->
      [tag | params] = part |> String.trim() |> String.split(";")
      quality = Enum.find_value(params, 1.0, &quality/1)
      {supported(tag), quality}
    end)
    |> Enum.filter(fn {locale, quality} -> locale != nil and quality > 0 end)
    |> Enum.sort_by(fn {_locale, quality} -> quality end, :desc)
    |> Enum.map(&elem(&1, 0))
    |> List.first()
  end

  defp quality(param) do
    case String.split(String.trim(param), "=") do
      ["q", value] ->
        case Float.parse(value) do
          {quality, _} -> quality
          :error -> nil
        end

      _ ->
        nil
    end
  end
end
