defmodule Refmd.Federation.HttpClientAndBlocklistTest do
  use Refmd.DataCase, async: false

  import Ecto.Query

  alias Refmd.Federation.{Blocklist, HttpClient}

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

  test "HttpClient opens circuit breaker after 5 consecutive failures and rejects invalid server names" do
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

  test "Blocklist validates server names and reloads ETS cache from database" do
    assert {:error, _} = Blocklist.block("127.0.0.1", "bad")
    assert {:error, :not_found} = Blocklist.unblock("never-blocked.example")

    {:ok, _} = Blocklist.block("prune-me.example", "test")
    assert "prune-me.example" in Blocklist.servers()

    Refmd.Repo.delete_all(from(e in Blocklist.Entry, where: e.server_name == "prune-me.example"))

    assert :ok = Blocklist.reload()
    refute "prune-me.example" in Blocklist.servers()

    # Default nil reason and GenServer :refresh tick
    assert {:ok, _} = Blocklist.block("default-reason.example")
    send(Process.whereis(Blocklist), :refresh)
    _ = :sys.get_state(Blocklist)
    assert Process.alive?(Process.whereis(Blocklist))
    assert :ok = Blocklist.unblock("default-reason.example")
  end

  test "HttpClient caches .well-known delegations, rejects disabled federation, and NetPolicy checks IPs" do
    Application.put_env(:refmd, :federation_transport, fn
      :get, "cached-del.example", "/.well-known/refmd/server", _, _ ->
        {:ok, %{status: 200, headers: [], body: ~s({"server":"app.cached-del.example:443"})}}

      :get, "cached-none.example", "/.well-known/refmd/server", _, _ ->
        {:ok, %{status: 404, headers: [], body: ""}}
    end)

    # First call populates cache; second call hits ETS cache for both {:ok, delegated} and :none
    assert {:ok, "app.cached-del.example:443"} =
             HttpClient.resolve_server_target("cached-del.example")

    assert {:ok, "app.cached-del.example:443"} =
             HttpClient.resolve_server_target("cached-del.example")

    assert {:ok, "cached-none.example"} = HttpClient.resolve_server_target("cached-none.example")
    assert {:ok, "cached-none.example"} = HttpClient.resolve_server_target("cached-none.example")

    # Disabled federation rejects signed_request immediately
    Application.put_env(:refmd, Refmd.Federation, enabled: false, server_name: "alpha.test")

    assert {:error, :federation_disabled} =
             HttpClient.signed_request(:get, "beta.test:8448", "/_refmd/federation/v1/state")

    # NetPolicy default opts and real DNS resolution for localhost
    assert Refmd.NetPolicy.allowed_ip?({1, 1, 1, 1})

    assert {:ok, {127, 0, 0, 1}} =
             Refmd.NetPolicy.resolve_and_validate("localhost", allow_loopback: true)
  end

  def mock_tuple_transport(:get, "tuple.example:8448", "/_refmd/key/v1/server", _headers, _body) do
    {:ok, %{status: 200, headers: [], body: "{}"}}
  end

  test "HttpTransport enforces .well-known port/self/denylist boundaries, tuple transport, and S2sAuth header grammar" do
    alias Refmd.Federation.{HttpTransport, PeerStore, S2sAuth}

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

    # Self-delegation, denylisted target, privileged port (<1024 != 443 when loopback disabled),
    # and out-of-range port (>65535) all fall back safely to the origin domain.
    assert {:ok, "self-del.example"} = HttpTransport.resolve_server_target("self-del.example")
    assert {:ok, "deny-del.example"} = HttpTransport.resolve_server_target("deny-del.example")
    assert {:ok, "priv-port.example"} = HttpTransport.resolve_server_target("priv-port.example")
    assert {:ok, "bad-port.example"} = HttpTransport.resolve_server_target("bad-port.example")
    assert {:ok, "target.example"} = HttpTransport.resolve_server_target("no-port.example")
    assert :ok = HttpTransport.clear_caches()

    # {Module, :fun} transport tuple and PeerStore peer lifecycle
    Application.put_env(:refmd, :federation_transport, {__MODULE__, :mock_tuple_transport})

    assert {:ok, %{status: 200}} =
             HttpTransport.unsigned_get("tuple.example:8448", "/_refmd/key/v1/server")

    ws = :crypto.strong_rand_bytes(16)
    assert :ok = PeerStore.register_peer(ws, "alpha.test")
    assert [] = PeerStore.list_peers(ws)
    assert :ok = PeerStore.register_peer(ws, "Peer.Example:8448")
    assert ["peer.example:8448"] = PeerStore.list_peers(ws)
    assert :ok = PeerStore.delete_workspace(ws)
    assert [] = PeerStore.list_peers(ws)

    # S2sAuth header grammar boundaries and disabled federation check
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
