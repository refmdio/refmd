defmodule RefmdWeb.SessionController do
  @moduledoc """
  JSON session endpoint used by the web client to end the browser cookie
  session cleanly during sign-out or account switching without depending on an
  unexpired HTML form CSRF token or an active user session.

  Enforces fail-closed CSRF verification: in addition to `RefmdWeb.Plugs.ApiCsrf`
  rejecting any mismatched `Sec-Fetch-Site` / `Origin` / `Referer` header, this
  endpoint requires an explicit `Content-Type: application/json` header and at
  least one positive same-origin signal (`Sec-Fetch-Site: same-origin`,
  same-origin `Origin`, or same-origin `Referer`).
  """

  use RefmdWeb, :controller

  alias RefmdWeb.Plugs.ApiCsrf
  alias RefmdWeb.Session

  def logout(conn, _params) do
    cond do
      not positive_same_origin?(conn) ->
        conn
        |> put_resp_header("cache-control", "no-store")
        |> put_resp_content_type("application/json")
        |> send_resp(403, ~s({"error":"cross_origin_forbidden"}))

      not json_content_type?(conn) ->
        conn
        |> put_resp_header("cache-control", "no-store")
        |> put_resp_content_type("application/json")
        |> send_resp(415, ~s({"error":"unsupported_media_type"}))

      true ->
        conn
        |> Session.sign_out()
        |> put_resp_header("cache-control", "no-store")
        |> send_resp(204, "")
    end
  end

  defp positive_same_origin?(conn) do
    get_req_header(conn, "sec-fetch-site") == ["same-origin"] or
      same_origin_header?(conn, "origin") or
      same_origin_header?(conn, "referer")
  end

  defp same_origin_header?(conn, header) do
    case get_req_header(conn, header) do
      [value] -> ApiCsrf.same_origin?(value, conn)
      _ -> false
    end
  end

  defp json_content_type?(conn) do
    case get_req_header(conn, "content-type") do
      [raw] ->
        raw
        |> String.split(";", parts: 2)
        |> hd()
        |> String.trim()
        |> String.downcase() == "application/json"

      _ ->
        false
    end
  end
end
