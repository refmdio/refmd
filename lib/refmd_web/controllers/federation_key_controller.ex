defmodule RefmdWeb.FederationKeyController do
  @moduledoc """
  Publishes this homeserver's self-signed ML-DSA-87 `ServerKeyDocument`
  (`GET /_refmd/key/v1/server`) for TOFU key pinning and rotation chaining.
  """

  use RefmdWeb, :controller

  alias Refmd.Federation.{Config, ServerKeyStore}

  def server(conn, _params) do
    if not Config.enabled?() do
      conn
      |> put_status(404)
      |> json(%{error: "federation_disabled"})
    else
      case ServerKeyStore.local_key_document() do
        {:ok, doc} ->
          conn
          |> put_resp_header("cache-control", "public, max-age=3600")
          |> json(%{
            server_name: Config.server_name(),
            document: Base.encode64(doc)
          })

        {:error, _} ->
          conn
          |> put_status(503)
          |> json(%{error: "key_unavailable"})
      end
    end
  end
end
