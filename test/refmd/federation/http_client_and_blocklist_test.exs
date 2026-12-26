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
end
