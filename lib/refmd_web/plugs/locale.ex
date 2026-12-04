defmodule RefmdWeb.Plugs.Locale do
  @moduledoc """
  Chooses the interface language of server pages and emails, English or
  Japanese (requirements, section 2.6): a `locale` query parameter, which is
  remembered in a cookie, then the cookie, then the browser's
  `accept-language`.
  """

  @behaviour Plug

  import Plug.Conn

  @locales ~w(en ja)
  @cookie "refmd_locale"

  @doc "The supported languages."
  def locales, do: @locales

  @impl true
  def init(opts), do: opts

  @impl true
  def call(conn, _opts) do
    conn = fetch_cookies(conn)

    {locale, conn} =
      case conn.query_params do
        %{"locale" => locale} when locale in @locales ->
          {locale,
           put_resp_cookie(conn, @cookie, locale, max_age: 365 * 24 * 60 * 60, same_site: "Lax")}

        _ ->
          {conn.cookies[@cookie] |> supported() || accepted(conn) || "en", conn}
      end

    Gettext.put_locale(RefmdWeb.Gettext, locale)
    assign(conn, :locale, locale)
  end

  defp supported(locale) when locale in @locales, do: locale
  defp supported(_), do: nil

  # The first supported language of accept-language, by quality.
  defp accepted(conn) do
    conn
    |> get_req_header("accept-language")
    |> Enum.flat_map(&String.split(&1, ","))
    |> Enum.map(fn part ->
      [tag | params] = part |> String.trim() |> String.split(";")
      quality = Enum.find_value(params, 1.0, &quality/1)
      {tag |> String.downcase() |> String.split("-") |> hd(), quality}
    end)
    |> Enum.filter(fn {tag, quality} -> tag in @locales and quality > 0 end)
    |> Enum.sort_by(fn {_tag, quality} -> quality end, :desc)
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
