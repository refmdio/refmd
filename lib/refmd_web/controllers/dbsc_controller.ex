defmodule RefmdWeb.DbscController do
  @moduledoc """
  W3C Device Bound Session Credentials (DBSC) registration and refresh
  endpoints (`POST /api/dbsc/register`, `POST /api/dbsc/refresh`).
  """

  use RefmdWeb, :controller

  alias Refmd.Accounts.{Dbsc, Tokens}

  plug :require_same_origin

  @doc "DBSC short-lived cookie name (`__Host-` prefixed when HTTPS cookies are enabled)."
  @spec cookie_name() :: String.t()
  def cookie_name do
    if secure_cookies?(), do: "__Host-refmd_dbsc", else: "refmd_dbsc"
  end

  @doc "Whether the DBSC cookie carries the `Secure` attribute."
  @spec secure_cookies?() :: boolean()
  def secure_cookies? do
    Application.get_env(:refmd, :secure_cookies, false)
  end

  @doc "Cookie options for `Plug.Conn.put_resp_cookie/4` and `delete_resp_cookie/3`."
  @spec cookie_opts() :: keyword()
  def cookie_opts do
    [
      path: "/",
      http_only: true,
      same_site: "Lax",
      secure: secure_cookies?(),
      max_age: Dbsc.cookie_max_age()
    ]
  end

  @doc "Cookie attributes string for DBSC JSON session instructions."
  @spec cookie_attributes() :: String.t()
  def cookie_attributes do
    if secure_cookies?() do
      "Path=/; HttpOnly; SameSite=Lax; Secure"
    else
      "Path=/; HttpOnly; SameSite=Lax"
    end
  end

  @doc """
  Formats the RFC 9651 `Secure-Session-Registration` response header value for
  `challenge`.
  """
  @spec registration_header(String.t()) :: String.t()
  def registration_header(challenge) when is_binary(challenge) do
    ~s|(ES384 ES256 RS256); path="/api/dbsc/register"; challenge="#{challenge}"|
  end

  @doc """
  Formats the RFC 9651 `Secure-Session-Challenge` response header value for
  `challenge` and `session_id`.
  """
  @spec challenge_header(String.t(), String.t()) :: String.t()
  def challenge_header(challenge, session_id)
      when is_binary(challenge) and is_binary(session_id) do
    ~s|"#{challenge}"; id="#{session_id}"|
  end

  @doc """
  Completes DBSC registration for the caller's active browser session, binds
  the browser's public key, and issues the initial short-lived DBSC cookie.
  """
  def register(conn, _params) do
    conn = put_resp_header(conn, "cache-control", "no-store")

    with token when is_binary(token) <- get_session(conn, "user_token"),
         {:ok, user, token_row} <- Tokens.verify_session(token),
         [proof] when is_binary(proof) <- get_req_header(conn, "secure-session-response"),
         {:ok, dbsc_session, cookie} <- Dbsc.register(user, token_row, proof) do
      conn
      |> put_resp_cookie(cookie_name(), cookie, cookie_opts())
      |> json(session_instructions(conn, dbsc_session.session_id))
    else
      {:error, :already_registered} ->
        conn |> put_status(:conflict) |> json(%{error: "already_registered"})

      _ ->
        conn |> put_status(:unauthorized) |> json(%{error: "invalid_registration"})
    end
  end

  @doc """
  Refreshes the short-lived DBSC cookie after verifying proof of possession
  of the device-bound key, or issues a `403` `Secure-Session-Challenge` when
  a fresh challenge is needed.
  """
  def refresh(conn, _params) do
    conn = put_resp_header(conn, "cache-control", "no-store")

    case extract_session_id(conn) do
      nil ->
        conn |> put_status(:bad_request) |> json(%{error: "missing_session_id"})

      session_id ->
        proof =
          case get_req_header(conn, "secure-session-response") do
            [value] when is_binary(value) and value != "" -> value
            _ -> nil
          end

        case Dbsc.refresh(session_id, proof) do
          {:ok, dbsc_session, cookie} ->
            conn
            |> put_resp_cookie(cookie_name(), cookie, cookie_opts())
            |> json(session_instructions(conn, dbsc_session.session_id))

          {:challenge, sid, challenge} ->
            conn
            |> put_resp_header("secure-session-challenge", challenge_header(challenge, sid))
            |> put_status(:forbidden)
            |> json(%{error: "challenge_required"})

          :terminate ->
            conn
            |> delete_resp_cookie(
              cookie_name(),
              Keyword.delete(cookie_opts(), :max_age)
            )
            |> json(%{session_identifier: session_id, continue: false})
        end
    end
  end

  defp extract_session_id(conn) do
    raw =
      case get_req_header(conn, "sec-secure-session-id") do
        [value | _] -> value
        [] -> List.first(get_req_header(conn, "sec-session-id"))
      end

    case raw do
      value when is_binary(value) ->
        trimmed = value |> String.trim() |> strip_sfv_quotes()
        if trimmed == "", do: nil, else: trimmed

      _ ->
        nil
    end
  end

  # RFC 9651 Structured Field String values are wrapped in double quotes.
  defp strip_sfv_quotes(value) do
    if String.starts_with?(value, "\"") and String.ends_with?(value, "\"") and
         byte_size(value) >= 2 do
      String.slice(value, 1..-2//1)
    else
      value
    end
  end

  defp session_instructions(conn, session_id) do
    origin = origin_url(conn)
    host = URI.parse(origin).host

    %{
      session_identifier: session_id,
      refresh_url: "/api/dbsc/refresh",
      scope: %{
        origin: origin,
        include_site: false,
        defer_requests: true,
        scope_specification: [
          %{type: "exclude", domain: host, path: "/api/dbsc/register"},
          %{type: "exclude", domain: host, path: "/api/dbsc/refresh"},
          %{type: "exclude", domain: host, path: "/logout"}
        ]
      },
      credentials: [
        %{
          type: "cookie",
          name: cookie_name(),
          attributes: cookie_attributes()
        }
      ]
    }
  end

  defp origin_url(conn) do
    url = RefmdWeb.Endpoint.url()

    if is_binary(url) and url != "" do
      String.trim_trailing(url, "/")
    else
      scheme = to_string(conn.scheme)
      "#{scheme}://#{conn.host}"
    end
  end

  defp require_same_origin(conn, _opts) do
    case RefmdWeb.Plugs.ApiCsrf.verify_same_origin(conn, allow_none: true, check_origin: false) do
      :ok ->
        conn

      {:error, :cross_origin} ->
        conn
        |> put_resp_header("cache-control", "no-store")
        |> put_status(:forbidden)
        |> json(%{error: "cross_origin_forbidden"})
        |> halt()
    end
  end
end
