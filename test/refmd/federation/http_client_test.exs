defmodule Refmd.Federation.HttpClientTest do
  use Refmd.DataCase, async: false

  alias Refmd.Federation.{HttpClient, HttpTransport, PeerStore, S2sAuth}

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})
    prev_fed = Application.get_env(:refmd, Refmd.Federation)
    prev_transport = Application.get_env(:refmd, :federation_transport)

    Application.put_env(:refmd, Refmd.Federation,
      enabled: true,
      server_name: "alpha.test",
      allowlist: [],
      denylist: [],
      allow_loopback: true
    )

    HttpClient.clear_caches()

    on_exit(fn ->
      Application.put_env(:refmd, Refmd.Federation, prev_fed || [])

      if prev_transport,
        do: Application.put_env(:refmd, :federation_transport, prev_transport),
        else: Application.delete_env(:refmd, :federation_transport)

      HttpClient.clear_caches()
    end)

    :ok
  end

  def mock_tuple_transport(:get, "tuple.example:8448", "/_refmd/key/v1/server", _headers, _body) do
    {:ok, %{status: 200, headers: [], body: "{}"}}
  end

  test "opens circuit breaker after 5 consecutive failures and rejects IP server names" do
    Application.put_env(:refmd, :federation_transport, fn _, _, _, _, _ ->
      {:error, :econnrefused}
    end)

    for _ <- 1..5 do
      assert {:error, :econnrefused} =
               HttpClient.unsigned_get("flaky.test:8448", "/_refmd/key/v1/server")
    end

    assert {:error, :circuit_open} =
             HttpClient.unsigned_get("flaky.test:8448", "/_refmd/key/v1/server")

    assert {:error, :invalid_server_name} = HttpClient.resolve_server_target("127.0.0.1")
  end

  test "caches .well-known delegations and rejects signed_request when federation is disabled" do
    Application.put_env(:refmd, :federation_transport, fn
      :get, "cached-del.example", "/.well-known/refmd/server", _, _ ->
        {:ok, %{status: 200, headers: [], body: ~s({"server":"app.cached-del.example:443"})}}

      :get, "cached-none.example", "/.well-known/refmd/server", _, _ ->
        {:ok, %{status: 404, headers: [], body: ""}}
    end)

    assert {:ok, "app.cached-del.example:443"} =
             HttpClient.resolve_server_target("cached-del.example")

    assert {:ok, "app.cached-del.example:443"} =
             HttpClient.resolve_server_target("cached-del.example")

    assert {:ok, "cached-none.example"} = HttpClient.resolve_server_target("cached-none.example")
    assert {:ok, "cached-none.example"} = HttpClient.resolve_server_target("cached-none.example")

    Application.put_env(:refmd, Refmd.Federation, enabled: false, server_name: "alpha.test")

    assert {:error, :federation_disabled} =
             HttpClient.signed_request(:get, "beta.test:8448", "/_refmd/federation/v1/state")
  end

  test "enforces .well-known port/self/denylist boundaries, tuple transport, batch PeerStore.register_peers/2, and S2sAuth grammar" do
    Application.put_env(:refmd, Refmd.Federation,
      enabled: true,
      server_name: "alpha.test",
      allowlist: [],
      denylist: ["denied.example"],
      allow_loopback: false
    )

    Application.put_env(:refmd, :federation_transport, fn
      :get, "self-del.example", "/.well-known/refmd/server", _, _ ->
        {:ok, %{status: 200, headers: [], body: ~s({"server":"alpha.test:8448"})}}

      :get, "deny-del.example", "/.well-known/refmd/server", _, _ ->
        {:ok, %{status: 200, headers: [], body: ~s({"server":"denied.example:8448"})}}

      :get, "priv-port.example", "/.well-known/refmd/server", _, _ ->
        {:ok, %{status: 200, headers: [], body: ~s({"server":"target.example:80"})}}

      :get, "bad-port.example", "/.well-known/refmd/server", _, _ ->
        {:ok, %{status: 200, headers: [], body: ~s({"server":"target.example:99999"})}}

      :get, "no-port.example", "/.well-known/refmd/server", _, _ ->
        {:ok, %{status: 200, headers: [], body: ~s({"server":"target.example"})}}
    end)

    assert {:ok, "self-del.example"} = HttpTransport.resolve_server_target("self-del.example")
    assert {:ok, "deny-del.example"} = HttpTransport.resolve_server_target("deny-del.example")
    assert {:ok, "priv-port.example"} = HttpTransport.resolve_server_target("priv-port.example")
    assert {:ok, "bad-port.example"} = HttpTransport.resolve_server_target("bad-port.example")
    assert {:ok, "target.example"} = HttpTransport.resolve_server_target("no-port.example")
    assert :ok = HttpTransport.clear_caches()

    Application.put_env(:refmd, :federation_transport, {__MODULE__, :mock_tuple_transport})

    assert {:ok, %{status: 200}} =
             HttpTransport.unsigned_get("tuple.example:8448", "/_refmd/key/v1/server")

    ws = :crypto.strong_rand_bytes(16)
    assert :ok = PeerStore.register_peer(ws, "alpha.test")
    assert [] = PeerStore.list_peers(ws)

    assert :ok =
             PeerStore.register_peers(ws, [
               "alpha.test",
               "denied.example",
               "127.0.0.1",
               "Peer.Example:8448",
               "peer.example:8448",
               "Gamma.Example:8448"
             ])

    assert Enum.sort(PeerStore.list_peers(ws)) == [
             "denied.example",
             "gamma.example:8448",
             "peer.example:8448"
           ]

    assert :ok = PeerStore.delete_workspace(ws)
    assert [] = PeerStore.list_peers(ws)

    nonce_b64 = Base.url_encode64(:crypto.strong_rand_bytes(16), padding: false)
    sig_b64 = Base.url_encode64("sig", padding: false)

    assert {:error, :malformed_header} = S2sAuth.parse_auth_header("Bearer token")

    assert {:error, :malformed_header} =
             S2sAuth.parse_auth_header(
               ~s(Refmd-S2S origin="b.test", origin="b.test", key_id="k", ts="1", nonce="#{nonce_b64}", sig="#{sig_b64}")
             )

    assert {:error, :malformed_header} =
             S2sAuth.parse_auth_header(
               ~s(Refmd-S2S origin="UPPER.TEST", key_id="k", ts="1", nonce="#{nonce_b64}", sig="#{sig_b64}")
             )

    assert {:error, :malformed_header} =
             S2sAuth.parse_auth_header(
               ~s(Refmd-S2S origin="b.test", key_id="k", ts="0", nonce="#{nonce_b64}", sig="#{sig_b64}")
             )

    Application.put_env(:refmd, Refmd.Federation, enabled: false, server_name: "alpha.test")

    assert {:error, :federation_disabled} =
             S2sAuth.authenticate(%{
               method: "GET",
               raw_path_and_query: "/_refmd/federation/v1/state",
               auth_header: "Refmd-S2S invalid",
               raw_body: "",
               presence?: false
             })
  end
end
