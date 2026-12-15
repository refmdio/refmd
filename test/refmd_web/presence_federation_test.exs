defmodule RefmdWeb.PresenceFederationTest do
  use RefmdWeb.ConnCase, async: false

  import Phoenix.ChannelTest

  alias Refmd.Federation.{Config, HttpClient, ServerKeyStore, State, Sync}
  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.Scopes

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})

    for {_, pid, _, _} <- DynamicSupervisor.which_children(Refmd.Sync.ScopeSupervisor) do
      DynamicSupervisor.terminate_child(Refmd.Sync.ScopeSupervisor, pid)
    end

    prev_fed = Application.get_env(:refmd, Refmd.Federation)
    prev_transport = Application.get_env(:refmd, :federation_transport)

    Application.put_env(:refmd, Refmd.Federation,
      enabled: true,
      server_name: "alpha.test",
      delegate_server: nil,
      allowlist: [],
      denylist: [],
      allowed_cidrs: [],
      allow_loopback: true,
      v2_writes_enabled: true
    )

    ServerKeyStore.clear_cache()
    HttpClient.clear_caches()
    RefmdWeb.Plugs.S2sAuth.clear_nonces()

    on_exit(fn ->
      Application.put_env(:refmd, Refmd.Federation, prev_fed || [])

      if prev_transport,
        do: Application.put_env(:refmd, :federation_transport, prev_transport),
        else: Application.delete_env(:refmd, :federation_transport)

      ServerKeyStore.clear_cache()
      HttpClient.clear_caches()
      RefmdWeb.Plugs.S2sAuth.clear_nonces()
    end)

    :ok
  end

  defp setup_remote_peer(peer_server) do
    {:ok, seed, pk} = Protocol.s2s_generate_signing_key()
    key_id = "ml-dsa-87:pres1"
    valid_until = Refmd.Clock.now_ms() + 6 * 24 * 60 * 60 * 1000
    {:ok, doc} = Protocol.server_key_document_sign(seed, peer_server, key_id, valid_until, [], [])
    {:ok, _} = ServerKeyStore.ingest_remote_document(peer_server, doc)
    %{server: peer_server, key_id: key_id, seed: seed, pk: pk}
  end

  defp sign_s2s_put(peer, path, raw_body, opts \\ []) do
    ts = Keyword.get(opts, :ts, Refmd.Clock.now_ms())
    nonce = Keyword.get(opts, :nonce, :crypto.strong_rand_bytes(16))
    destination = Config.server_name()

    {:ok, sig} =
      Protocol.s2s_sign_request(
        peer.seed,
        peer.key_id,
        peer.server,
        destination,
        "PUT",
        path,
        ts,
        nonce,
        raw_body
      )

    header =
      ~s(Refmd-S2S origin="#{peer.server}",key_id="#{peer.key_id}",ts="#{ts}",nonce="#{Base.url_encode64(nonce, padding: false)}",sig="#{Base.url_encode64(sig, padding: false)}")

    build_conn()
    |> put_req_header("authorization", header)
    |> put_req_header("content-type", "application/json")
    |> put_req_header("accept", "application/json")
    |> put(path, raw_body)
  end

  # Sets up a verified workspace with `owner` as a local user and `member` as a
  # remote user hosted on `peer_server`.
  defp setup_federated_workspace(peer_server) do
    scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()
    owner = Base.decode64!(scenario["owner"])
    member = Base.decode64!(scenario["member"])
    workspace = Base.decode64!(scenario["workspace"])
    resource = Base.decode64!(scenario["resource"])
    [owner_creation, member_creation, creation, add_member | _] = scenario["steps"]

    assert {:ok, _} =
             Scopes.submit(:account, owner, Base.decode64!(owner_creation["submission"]), owner)

    assert {:ok, _} =
             Scopes.submit(
               :account,
               member,
               Base.decode64!(member_creation["submission"]),
               member
             )

    assert {:ok, _} =
             Scopes.submit(:workspace, workspace, Base.decode64!(creation["submission"]), owner)

    assert {:ok, _} =
             Scopes.submit(:workspace, workspace, Base.decode64!(add_member["submission"]), owner)

    {:ok, user} = Refmd.Accounts.register_without_password("owner-pres@alpha.test")
    {:ok, user} = Refmd.Accounts.bind_account(user, owner)

    now = DateTime.utc_now()

    Repo.insert_all("remote_accounts", [
      %{
        account_id: member,
        home_server: peer_server,
        handle: "member",
        last_fetched_at: now,
        inserted_at: now,
        updated_at: now
      }
    ])

    Sync.register_peer(workspace, peer_server)

    %{
      user: user,
      owner: owner,
      member: member,
      workspace: workspace,
      resource: resource,
      ws_b64: Base.url_encode64(workspace, padding: false),
      res_b64: Base.url_encode64(resource, padding: false)
    }
  end

  describe "PUT /_refmd/federation/v1/presence ephemeral EDU relay" do
    test "relays inbound S2S presence to local ResourceChannel with zero DB writes and no echo loop" do
      peer = setup_remote_peer("beta-relay.test")
      ctx = setup_federated_workspace(peer.server)
      parent = self()

      Application.put_env(:refmd, :federation_transport, fn method, dest, path, headers, body ->
        send(parent, {:outbound_presence, method, dest, path, headers, body})
        {:ok, %{status: 200, headers: [], body: ~s({"ok":true})}}
      end)

      socket =
        socket(RefmdWeb.UserSocket, "user:#{ctx.user.id}", %{
          user_id: ctx.user.id,
          account: ctx.owner
        })

      {:ok, _, _channel_socket} =
        subscribe_and_join(
          socket,
          RefmdWeb.ResourceChannel,
          "resource:#{ctx.ws_b64}:#{ctx.res_b64}",
          %{}
        )

      objects_before = Repo.aggregate("objects", :count)
      payload_bytes = <<1, 2, 3, 4, 5, 6, 7, 8>>

      body =
        Jason.encode!(%{
          workspace: ctx.ws_b64,
          resource: ctx.res_b64,
          message: Base.encode64(payload_bytes)
        })

      conn = sign_s2s_put(peer, "/_refmd/federation/v1/presence", body)
      assert json_response(conn, 200) == %{"ok" => true}

      # Local ResourceChannel receives the exact binary frame.
      assert_push "presence", {:binary, ^payload_bytes}

      # Zero DB persistence (objects, outbox, and even S2S nonces table untouched).
      assert Repo.aggregate("objects", :count) == objects_before
      assert Repo.aggregate("federation_outbox", :count) == 0
      assert Repo.aggregate("federation_s2s_nonces", :count) == 0

      # No echo loop back to remote peers.
      refute_receive {:outbound_presence, _, _, _, _, _}, 100
    end

    test "local ResourceChannel presence fans out asynchronously to participating peers with zero outbox persistence" do
      peer = setup_remote_peer("beta-out.test")
      ctx = setup_federated_workspace(peer.server)
      parent = self()

      Application.put_env(:refmd, :federation_transport, fn method, dest, path, headers, body ->
        send(parent, {:outbound_presence, method, dest, path, headers, body})
        {:ok, %{status: 200, headers: [], body: ~s({"ok":true})}}
      end)

      socket =
        socket(RefmdWeb.UserSocket, "user:#{ctx.user.id}", %{
          user_id: ctx.user.id,
          account: ctx.owner
        })

      {:ok, _, channel_socket} =
        subscribe_and_join(
          socket,
          RefmdWeb.ResourceChannel,
          "resource:#{ctx.ws_b64}:#{ctx.res_b64}",
          %{}
        )

      local_msg = <<9, 8, 7, 6>>
      Phoenix.ChannelTest.push(channel_socket, "presence", {:binary, local_msg})

      assert_receive {:outbound_presence, :put, "beta-out.test", "/_refmd/federation/v1/presence",
                      headers, body},
                     1_000

      assert Enum.any?(headers, fn {k, v} ->
               k == "authorization" and String.starts_with?(v, "Refmd-S2S origin=\"alpha.test\"")
             end)

      decoded = Jason.decode!(body)
      assert decoded["workspace"] == ctx.ws_b64
      assert decoded["resource"] == ctx.res_b64
      assert Base.decode64!(decoded["message"]) == local_msg

      # Presence is strictly ephemeral: never queued in federation_outbox.
      assert Repo.aggregate("federation_outbox", :count) == 0
    end

    test "rejects non-member peer with 403 and delivers nothing to ResourceChannel" do
      _member_peer = setup_remote_peer("beta-acl.test")
      outsider = setup_remote_peer("outsider.test")
      ctx = setup_federated_workspace("beta-acl.test")

      socket =
        socket(RefmdWeb.UserSocket, "user:#{ctx.user.id}", %{
          user_id: ctx.user.id,
          account: ctx.owner
        })

      {:ok, _, _} =
        subscribe_and_join(
          socket,
          RefmdWeb.ResourceChannel,
          "resource:#{ctx.ws_b64}:#{ctx.res_b64}",
          %{}
        )

      body =
        Jason.encode!(%{
          workspace: ctx.ws_b64,
          resource: ctx.res_b64,
          message: Base.encode64(<<42, 43>>)
        })

      conn = sign_s2s_put(outsider, "/_refmd/federation/v1/presence", body)
      assert json_response(conn, 403) == %{"error" => "forbidden"}
      refute_push "presence", _
    end

    test "rejects payloads larger than 16 KiB with 413 and empty payloads with 400" do
      peer = setup_remote_peer("beta-size.test")
      ctx = setup_federated_workspace(peer.server)

      oversized = :binary.copy(<<0xAA>>, 16 * 1024 + 1)

      body_too_large =
        Jason.encode!(%{
          workspace: ctx.ws_b64,
          resource: ctx.res_b64,
          message: Base.encode64(oversized)
        })

      conn1 = sign_s2s_put(peer, "/_refmd/federation/v1/presence", body_too_large)
      assert json_response(conn1, 413) == %{"error" => "too_large"}

      body_empty =
        Jason.encode!(%{
          workspace: ctx.ws_b64,
          resource: ctx.res_b64,
          message: ""
        })

      conn2 = sign_s2s_put(peer, "/_refmd/federation/v1/presence", body_empty)
      assert json_response(conn2, 400) == %{"error" => "invalid"}
    end

    test "enforces replay protection in ETS and 20 msg/s rate limit per origin x workspace" do
      peer = setup_remote_peer("beta-rl.test")
      ctx = setup_federated_workspace(peer.server)

      body =
        Jason.encode!(%{
          workspace: ctx.ws_b64,
          resource: ctx.res_b64,
          message: Base.encode64(<<1, 2, 3>>)
        })

      # 1. Exact nonce replay rejected with 401.
      nonce = :crypto.strong_rand_bytes(16)
      conn_ok = sign_s2s_put(peer, "/_refmd/federation/v1/presence", body, nonce: nonce)
      assert json_response(conn_ok, 200) == %{"ok" => true}

      conn_replay = sign_s2s_put(peer, "/_refmd/federation/v1/presence", body, nonce: nonce)
      assert json_response(conn_replay, 401) == %{"error" => "replayed"}

      # Expired nonce slot can be cleanly overwritten via ETS select_replace.
      now_ms = Refmd.Clock.now_ms()
      expired_nonce = :crypto.strong_rand_bytes(16)
      assert :ok = State.record_presence_nonce("beta.test", expired_nonce, now_ms - 1, now_ms)

      assert :ok =
               State.record_presence_nonce("beta.test", expired_nonce, now_ms + 60_000, now_ms)

      assert {:error, :replayed} =
               State.record_presence_nonce("beta.test", expired_nonce, now_ms + 60_000, now_ms)

      # 2. Fill the 1-second 20 msg/s bucket deterministically and verify HTTP 429.
      params = %{
        "workspace" => ctx.ws_b64,
        "resource" => ctx.res_b64,
        "message" => Base.encode64(<<1, 2, 3>>)
      }

      results =
        for _ <- 1..20 do
          Refmd.Federation.Presence.receive_presence(peer.server, params)
        end

      assert Enum.count(results, &(&1 == :ok)) >= 19

      conn_limited = sign_s2s_put(peer, "/_refmd/federation/v1/presence", body)
      assert json_response(conn_limited, 429) == %{"error" => "rate_limited"}
    end

    test "random unknown workspace IDs return 403 without spawning ScopeServer processes, and rejects >60s skew" do
      outsider = setup_remote_peer("scanner.test")
      before_count = length(DynamicSupervisor.which_children(Refmd.Sync.ScopeSupervisor))

      for _ <- 1..5 do
        fake_ws = Base.url_encode64(:crypto.strong_rand_bytes(16), padding: false)
        fake_res = Base.url_encode64(:crypto.strong_rand_bytes(16), padding: false)

        body =
          Jason.encode!(%{
            workspace: fake_ws,
            resource: fake_res,
            message: Base.encode64(<<1, 2>>)
          })

        conn = sign_s2s_put(outsider, "/_refmd/federation/v1/presence", body)
        assert json_response(conn, 403) == %{"error" => "forbidden"}
      end

      after_count = length(DynamicSupervisor.which_children(Refmd.Sync.ScopeSupervisor))
      assert after_count == before_count

      # Presence enforces tight ±60s clock skew (90s old request is rejected with 401).
      stale_body =
        Jason.encode!(%{
          workspace: Base.url_encode64(:crypto.strong_rand_bytes(16), padding: false),
          resource: Base.url_encode64(:crypto.strong_rand_bytes(16), padding: false),
          message: Base.encode64(<<1, 2>>)
        })

      conn_stale =
        sign_s2s_put(outsider, "/_refmd/federation/v1/presence", stale_body,
          ts: Refmd.Clock.now_ms() - 90_000
        )

      assert json_response(conn_stale, 401) == %{"error" => "unauthorized"}

      # Peer cache rejects stale TOCTOU writes after invalidation.
      ws = :crypto.strong_rand_bytes(16)
      now_ms = Refmd.Clock.now_ms()
      gen = State.peer_cache_gen(ws)
      State.invalidate_cached_peers(ws)
      State.put_cached_peers(ws, ["removed.test"], 5_000, now_ms, gen)
      assert :miss == State.get_cached_peers(ws, now_ms)
    end
  end
end
