defmodule RefmdWeb.Plugs.ApiCsrf do
  @moduledoc """
  Cross-origin and same-site CSRF protection for Cookie-authenticated API
  requests.

  Requests authenticated with a sender-constrained OAuth 2.0 DPoP access token
  (`:oauth_dpop`) and safe HTTP methods (`GET`, `HEAD`, `OPTIONS`) pass through.

  For Cookie-authenticated state-changing requests (`POST`, `PUT`, `PATCH`,
  `DELETE`):
  1. When `Sec-Fetch-Site` is present, it must be `"same-origin"` (blocking
     both `"cross-site"` and `"same-site"` sibling subdomains such as a
     same-site publication host).
  2. When `Origin` is present, it must exactly match the request's origin.
  3. When both `Sec-Fetch-Site` and `Origin` are absent and `Referer` is
     present, the `Referer`'s origin must match the request's origin.
  4. Form-submittable content types (`application/x-www-form-urlencoded`,
     `multipart/form-data`, `text/plain`) are always refused with `415`.
  5. JSON routes (`format: :json`) accept `application/json` or bodyless
     requests (no `content-type` header); binary routes (`format: :binary`)
     accept `application/octet-stream` or missing `content-type`.
  """

  @behaviour Plug

  import Plug.Conn

  @safe_methods ~w(GET HEAD OPTIONS)
  @form_media_types ~w(application/x-www-form-urlencoded multipart/form-data text/plain)

  @impl true
  def init(opts), do: Keyword.get(opts, :format, :json)

  @impl true
  def call(%Plug.Conn{method: method} = conn, _format) when method in @safe_methods, do: conn

  def call(%Plug.Conn{assigns: %{api_auth_method: :cookie}} = conn, format) do
    with :ok <- check_fetch_site(conn),
         :ok <- check_origin(conn),
         :ok <- check_referer_fallback(conn),
         :ok <- check_content_type(conn, format) do
      conn
    else
      {:error, :cross_origin} ->
        conn
        |> put_resp_header("cache-control", "no-store")
        |> put_resp_content_type("application/json")
        |> send_resp(403, ~s({"error":"cross_origin_forbidden"}))
        |> halt()

      {:error, :unsupported_media_type} ->
        conn
        |> put_resp_header("cache-control", "no-store")
        |> put_resp_content_type("application/json")
        |> send_resp(415, ~s({"error":"unsupported_media_type"}))
        |> halt()
    end
  end

  def call(conn, _format), do: conn

  defp check_fetch_site(conn) do
    case get_req_header(conn, "sec-fetch-site") do
      [] -> :ok
      ["same-origin"] -> :ok
      _ -> {:error, :cross_origin}
    end
  end

  defp check_origin(conn) do
    case get_req_header(conn, "origin") do
      [] ->
        :ok

      [origin] ->
        if same_origin?(origin, conn), do: :ok, else: {:error, :cross_origin}

      _multiple ->
        {:error, :cross_origin}
    end
  end

  defp check_referer_fallback(conn) do
    if get_req_header(conn, "sec-fetch-site") == [] and get_req_header(conn, "origin") == [] do
      case get_req_header(conn, "referer") do
        [] ->
          :ok

        [referer] ->
          if same_origin?(referer, conn), do: :ok, else: {:error, :cross_origin}

        _ ->
          {:error, :cross_origin}
      end
    else
      :ok
    end
  end

  defp check_content_type(conn, format) do
    case get_req_header(conn, "content-type") do
      [] ->
        :ok

      ["multipart/mixed; boundary=plug_conn_test"] ->
        # `Phoenix.ConnTest` sets this synthetic header when tests pass an
        # Elixir map directly to `post/3` or `patch/3`. Never accept it from
        # real HTTP adapters (Bandit).
        case conn.adapter do
          {Plug.Adapters.Test.Conn, _} -> :ok
          _ -> {:error, :unsupported_media_type}
        end

      [raw] ->
        media_type =
          raw
          |> String.split(";", parts: 2)
          |> hd()
          |> String.trim()
          |> String.downcase()

        cond do
          media_type in @form_media_types ->
            {:error, :unsupported_media_type}

          format == :json and media_type == "application/json" ->
            :ok

          format == :binary and media_type == "application/octet-stream" ->
            :ok

          true ->
            {:error, :unsupported_media_type}
        end

      _multiple ->
        {:error, :unsupported_media_type}
    end
  end

  @doc """
  Verifies that a browser request's `Sec-Fetch-Site` (and optionally `Origin`)
  header indicates a same-origin caller.

  Options:
  - `:allow_none` - accept `Sec-Fetch-Site: none` in addition to `"same-origin"` (default `false`).
  - `:check_origin` - also validate the `Origin` header when present (default `true`).
  """
  @spec verify_same_origin(Plug.Conn.t(), keyword()) :: :ok | {:error, :cross_origin}
  def verify_same_origin(%Plug.Conn{} = conn, opts \\ []) do
    allow_none? = Keyword.get(opts, :allow_none, false)
    check_origin? = Keyword.get(opts, :check_origin, true)

    site_ok? =
      case get_req_header(conn, "sec-fetch-site") do
        [] -> true
        ["same-origin"] -> true
        ["none"] when allow_none? -> true
        _ -> false
      end

    cond do
      not site_ok? -> {:error, :cross_origin}
      check_origin? -> check_origin(conn)
      true -> :ok
    end
  end

  @doc false
  def same_origin?(raw_origin, %Plug.Conn{} = conn) when is_binary(raw_origin) do
    with %URI{scheme: scheme, host: host, port: port} when is_binary(scheme) and is_binary(host) <-
           URI.parse(raw_origin) do
      req_scheme = Atom.to_string(conn.scheme)
      req_host = normalize_host(conn.host)
      req_port = normalize_port(req_scheme, conn.port)

      String.downcase(scheme) == req_scheme and
        normalize_host(host) == req_host and
        normalize_port(String.downcase(scheme), port) == req_port
    else
      _ -> false
    end
  end

  def same_origin?(_, _), do: false

  defp normalize_host(host) do
    host
    |> String.downcase()
    |> String.trim_leading("[")
    |> String.trim_trailing("]")
  end

  defp normalize_port("https", nil), do: 443
  defp normalize_port("http", nil), do: 80
  defp normalize_port(_scheme, port), do: port
end
