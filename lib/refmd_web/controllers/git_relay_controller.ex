defmodule RefmdWeb.GitRelayController do
  @moduledoc """
  HTTP token issuance and WebSocket upgrade endpoints for the zero-knowledge
  Git tunnel relay.
  """

  use RefmdWeb, :controller

  alias RefmdWeb.GitRelay.{Policy, Socket, Token}

  @subprotocol_prefix "refmd-git-relay."

  @doc """
  `POST /api/git-relay/token` (authenticated users only).

  Issues a 60-second single-use token authorizing one binary WebSocket tunnel
  to `{host, port, proto}` (`"tls"` or `"ssh"`).
  """
  def token(conn, params) do
    if not Policy.enabled?() do
      conn |> put_status(:not_found) |> json(%{error: "git_relay_disabled"})
    else
      with {:ok, target} <-
             Policy.validate_target(params["host"], params["port"], params["proto"]) do
        user = conn.assigns.current_user
        signed = Token.issue(user.id, target)

        json(conn, %{
          token: signed,
          url: relay_ws_url(conn),
          expires_in: Token.max_age()
        })
      else
        {:error, reason} ->
          conn
          |> put_status(:unprocessable_entity)
          |> json(%{error: Atom.to_string(reason)})
      end
    end
  end

  @doc """
  `GET /api/git-relay/connect` — upgrades to a raw binary WebSocket tunnel.

  Authenticates via the single-use token passed in `Sec-WebSocket-Protocol:
  refmd-git-relay.<token>` (preferred, keeps tokens out of URLs/logs) or the
  `token` query parameter.
  """
  def connect(conn, params) do
    if not Policy.enabled?() do
      conn |> put_status(:not_found) |> json(%{error: "git_relay_disabled"})
    else
      {raw_token, echo_proto} = extract_token(conn, params)

      with :ok <- check_browser_origin(conn),
           {:ok, claims} <- Token.verify_and_consume(raw_token),
           {:ok, ip} <- Policy.resolve_and_validate(claims.host) do
        conn =
          if echo_proto do
            put_resp_header(conn, "sec-websocket-protocol", echo_proto)
          else
            conn
          end

        WebSockAdapter.upgrade(
          conn,
          Socket,
          Map.put(claims, :ip, ip),
          timeout: 60_000,
          max_frame_size: 4 * 1024 * 1024
        )
      else
        {:error, reason} when reason in [:invalid_token, :replayed, :expired] ->
          conn |> put_status(:unauthorized) |> json(%{error: Atom.to_string(reason)})

        {:error, reason} ->
          conn |> put_status(:forbidden) |> json(%{error: Atom.to_string(reason)})
      end
    end
  end

  defp check_browser_origin(conn) do
    with :ok <- check_sec_fetch_site(conn),
         :ok <- check_origin_header(conn) do
      :ok
    end
  end

  defp check_sec_fetch_site(conn) do
    case get_req_header(conn, "sec-fetch-site") do
      [] -> :ok
      ["same-origin"] -> :ok
      _ -> {:error, :cross_origin_forbidden}
    end
  end

  defp check_origin_header(conn) do
    case get_req_header(conn, "origin") do
      [] ->
        :ok

      [origin] ->
        if RefmdWeb.Plugs.ApiCsrf.same_origin?(origin, conn),
          do: :ok,
          else: {:error, :cross_origin_forbidden}

      _ ->
        {:error, :cross_origin_forbidden}
    end
  end

  defp extract_token(conn, params) do
    subproto =
      conn
      |> get_req_header("sec-websocket-protocol")
      |> Enum.flat_map(&String.split(&1, ","))
      |> Enum.map(&String.trim/1)
      |> Enum.find(&String.starts_with?(&1, @subprotocol_prefix))

    case subproto do
      @subprotocol_prefix <> tok when tok != "" -> {tok, subproto}
      _ -> {params["token"], nil}
    end
  end

  defp relay_ws_url(conn) do
    case Policy.external_url() do
      url when is_binary(url) ->
        url

      nil ->
        scheme = if conn.scheme == :https, do: "wss", else: "ws"
        port = if conn.port in [80, 443], do: "", else: ":#{conn.port}"
        "#{scheme}://#{conn.host}#{port}/api/git-relay/connect"
    end
  end
end
