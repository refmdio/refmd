defmodule RefmdWeb.Plugs.Locale do
  @moduledoc """
  Chooses the interface language of server pages and emails among the
  languages that have translations in `priv/gettext` (requirements, section
  2.6): a `locale` query parameter, which is remembered in a cookie, then the
  cookie, then the browser's `accept-language`, then English. Adding a
  language is adding its translations (`mix gettext.merge priv/gettext
  --locale LANG`); tags match exactly (`pt-BR`) or by their primary language
  (`ja-JP` for `ja`). `locale=system` forgets the choice.

  Assigns `locale`, the language in use, and `languages`, the choices a page
  offers: the system's language and each supported one, with the page's
  address in it.
  """

  @behaviour Plug

  use Gettext, backend: Refmd.Gettext
  import Plug.Conn

  @cookie "refmd_locale"
  @secure_cookie Application.compile_env(:refmd, :secure_cookies, false)
  @skipped_prefixes ~w(_refmd .well-known healthz readyz)

  # Each language's name in that language.
  @names %{
    "en" => "English",
    "de" => "Deutsch",
    "fr" => "Français",
    "ja" => "日本語",
    "ko" => "한국어",
    "zh_CN" => "简体中文"
  }

  @doc "The supported languages: those with translations, English first."
  def locales do
    known = Gettext.known_locales(Refmd.Gettext)
    ["en" | Enum.sort(known -- ["en"])]
  end

  @doc "Formats a Gettext locale tag (e.g. `zh_CN`) as a BCP 47 HTML `lang` attribute (`zh-CN`)."
  def html_lang(locale) when is_binary(locale) and locale != "",
    do: String.replace(locale, "_", "-")

  def html_lang(_), do: "en"

  @impl true
  def init(opts), do: opts

  @impl true
  def call(%Plug.Conn{path_info: [first | _]} = conn, _opts) when first in @skipped_prefixes,
    do: conn

  # API endpoints do not render HTML language switchers or emit locale cookies,
  # but still set Gettext's process locale so API-triggered emails (e.g.
  # invitations, password reset codes, email changes) use the user's language.
  def call(%Plug.Conn{path_info: ["api" | _]} = conn, _opts) do
    conn = fetch_cookies(conn)
    locale = supported(conn.cookies[@cookie]) || accepted(conn) || "en"
    Gettext.put_locale(Refmd.Gettext, locale)
    assign(conn, :locale, locale)
  end

  def call(conn, _opts) do
    conn = fetch_cookies(conn)
    cookie_locale = supported(conn.cookies[@cookie])

    {locale, chosen, conn} =
      case conn.query_params do
        %{"locale" => "system"} ->
          {accepted(conn) || "en", "system",
           delete_resp_cookie(conn, @cookie, same_site: "Lax", secure: @secure_cookie)}

        %{"locale" => requested} when is_binary(requested) ->
          case supported(requested) do
            nil ->
              {cookie_locale || accepted(conn) || "en", cookie_locale || "system", conn}

            locale ->
              {locale, locale,
               put_resp_cookie(conn, @cookie, locale,
                 max_age: 365 * 24 * 60 * 60,
                 same_site: "Lax",
                 secure: @secure_cookie
               )}
          end

        _ ->
          {cookie_locale || accepted(conn) || "en", cookie_locale || "system", conn}
      end

    Gettext.put_locale(Refmd.Gettext, locale)

    conn
    |> assign(:locale, locale)
    |> assign(:languages, languages(conn, chosen))
  end

  defp languages(conn, chosen) do
    system = %{
      choice: "system",
      label: gettext("System"),
      lang: nil
    }

    [
      system
      | Enum.map(locales(), &%{choice: &1, label: Map.get(@names, &1, &1), lang: html_lang(&1)})
    ]
    |> Enum.map(fn language ->
      query = conn.query_params |> Map.put("locale", language.choice) |> URI.encode_query()

      language
      |> Map.put(:url, conn.request_path <> "?" <> query)
      |> Map.put(:current, language.choice == chosen)
    end)
  end

  # A supported language for a tag: the exact tag (`zh_CN` for `zh-CN`),
  # script-implied region (`zh-Hans` -> `zh_CN`), or its primary language.
  defp supported(tag) when is_binary(tag) do
    locales = locales()
    normalized = String.replace(tag, "-", "_")
    parts = String.split(normalized, "_")
    primary = parts |> hd() |> String.downcase()

    Enum.find(locales, &(String.downcase(&1) == String.downcase(normalized))) ||
      Enum.find(locales, &(&1 == primary)) ||
      case {primary, Enum.map(parts, &String.downcase/1)} do
        {"zh", ["zh", "hans" | _]} ->
          Enum.find(locales, &(&1 == "zh_CN"))

        {"zh", ["zh", region | _]} when region in ["cn", "sg", "my"] ->
          Enum.find(locales, &(&1 == "zh_CN"))

        {"zh", ["zh"]} ->
          Enum.find(locales, &(&1 == "zh_CN"))

        _ ->
          nil
      end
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
