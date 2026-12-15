defmodule RefmdWeb.WellKnownController do
  @moduledoc """
  Public Matrix-style `.well-known` discovery endpoints for RefMD federation
  (`/.well-known/refmd/server` and `/.well-known/refmd/client`).

  Served with `Access-Control-Allow-Origin: *` and excluded from COEP/CORP
  by `RefmdWeb.Plugs.Isolation`.
  """

  use RefmdWeb, :controller

  alias Refmd.Federation.Config

  def server(conn, _params) do
    if Config.enabled?() do
      conn
      |> put_resp_header("access-control-allow-origin", "*")
      |> put_resp_header("cache-control", "public, max-age=3600")
      |> json(%{server: Config.delegate_server()})
    else
      send_resp(conn, 404, "")
    end
  end

  def client(conn, _params) do
    base_url = RefmdWeb.Endpoint.url()

    conn
    |> put_resp_header("access-control-allow-origin", "*")
    |> put_resp_header("cache-control", "public, max-age=3600")
    |> json(%{
      server_name: Config.server_name(),
      base_url: base_url,
      federation_enabled: Config.enabled?(),
      capabilities: Config.capabilities()
    })
  end
end
