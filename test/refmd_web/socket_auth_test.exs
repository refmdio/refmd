defmodule RefmdWeb.SocketAuthTest do
  use RefmdWeb.ConnCase, async: true

  # Connections through the endpoint, as clients make them: the token travels
  # in the WebSocket subprotocol rather than in the URL.
  defp upgrade(path, protocols) do
    build_conn(:get, path)
    |> Map.put(:host, "localhost")
    |> put_req_header("connection", "upgrade")
    |> put_req_header("upgrade", "websocket")
    |> put_req_header("sec-websocket-version", "13")
    |> put_req_header("sec-websocket-key", Base.encode64(:crypto.strong_rand_bytes(16)))
    |> put_req_header("sec-websocket-protocol", Enum.join(protocols, ", "))
    |> RefmdWeb.Endpoint.call([])
  end

  defp bearer(token), do: "base64url.bearer.phx." <> Base.url_encode64(token, padding: false)

  test "the account socket reads the token from the subprotocol" do
    token = RefmdWeb.SocketToken.issue(Refmd.AccountsFixtures.user_fixture())
    conn = upgrade("/socket/websocket?vsn=2.0.0", ["phoenix", bearer(token)])
    assert conn.private[:phoenix_transport_auth_token] == token
    refute conn.status == 403

    refused = upgrade("/socket/websocket?vsn=2.0.0", ["phoenix", bearer("forged")])
    assert refused.status == 403
  end

  test "the guest socket reads the token from the subprotocol" do
    conn = upgrade("/guest_socket/websocket?vsn=2.0.0", ["phoenix", bearer("forged")])
    assert conn.private[:phoenix_transport_auth_token] == "forged"
    assert conn.status == 403
  end

  test "Bandit websocket_options allow 16 MiB frames and fragmented messages after config merges" do
    ws_opts = RefmdWeb.Endpoint.config(:http)[:websocket_options]
    assert ws_opts[:max_frame_size] == 16 * 1024 * 1024
    assert ws_opts[:max_fragmented_message_size] == 16 * 1024 * 1024
  end

  test "SocketToken.verify rejects malformed and nil tokens" do
    assert :error = RefmdWeb.SocketToken.verify("not-a-valid-token")
    assert :error = RefmdWeb.SocketToken.verify(nil)
  end
end
