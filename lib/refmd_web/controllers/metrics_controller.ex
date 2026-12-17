defmodule RefmdWeb.MetricsController do
  @moduledoc """
  Prometheus `/metrics` scrape endpoint.

  Access policy:
  - When `REFMD_METRICS_TOKEN` (`config :refmd, :metrics_token`) is set,
    requires `Authorization: Bearer <token>` (constant-time comparison).
  - When no token is set, allows only direct (non-proxied) loopback requests
    (`127.0.0.1` / `::1`) with no forwarding headers so operator metrics are
    never exposed publicly behind a local reverse proxy.
  """

  use RefmdWeb, :controller

  alias RefmdWeb.Metrics

  def index(conn, _params) do
    if authorized?(conn) do
      conn
      |> put_resp_content_type("text/plain; version=0.0.4", "utf-8")
      |> put_resp_header("cache-control", "no-store")
      |> send_resp(200, Metrics.scrape())
    else
      send_resp(conn, 404, "Not found")
    end
  end

  defp authorized?(conn) do
    case Application.get_env(:refmd, :metrics_token) do
      token when is_binary(token) and token != "" ->
        case get_req_header(conn, "authorization") do
          ["Bearer " <> provided] ->
            byte_size(provided) == byte_size(token) and
              Plug.Crypto.secure_compare(provided, token)

          _ ->
            false
        end

      _ ->
        direct_loopback?(conn)
    end
  end

  defp direct_loopback?(conn) do
    conn.private[:refmd_trusted_proxy] != true and
      conn.private[:refmd_forwarded_for_invalid] != true and
      get_req_header(conn, "x-forwarded-for") == [] and
      get_req_header(conn, "forwarded") == [] and
      loopback?(conn.remote_ip) and
      loopback?(peer_address(conn))
  end

  defp peer_address(conn) do
    case Plug.Conn.get_peer_data(conn) do
      %{address: addr} when is_tuple(addr) -> addr
      _ -> conn.remote_ip
    end
  rescue
    _ -> conn.remote_ip
  end

  defp loopback?(ip) do
    case unmap_ipv4(ip) do
      {127, _, _, _} -> true
      {0, 0, 0, 0, 0, 0, 0, 1} -> true
      _ -> false
    end
  end

  defp unmap_ipv4({0, 0, 0, 0, 0, 0xFFFF, hi, lo}) do
    {Bitwise.bsr(hi, 8), Bitwise.band(hi, 0xFF), Bitwise.bsr(lo, 8), Bitwise.band(lo, 0xFF)}
  end

  defp unmap_ipv4(ip), do: ip
end
