defmodule RefmdWeb.FederationTest do
  use RefmdWeb.ConnCase, async: false

  import Ecto.Query
  import Phoenix.ChannelTest

  alias Refmd.Federation.{Config, HttpClient, Outbox, ServerKeyStore}
  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.{ObjectType, Quotas, Scopes}

  require ObjectType

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})

    for {_, pid, _, _} <- DynamicSupervisor.which_children(Refmd.Sync.ScopeSupervisor) do
      DynamicSupervisor.terminate_child(Refmd.Sync.ScopeSupervisor, pid)
    end

    prev_fed = Application.get_env(:refmd, Refmd.Federation)
    prev_transport = Application.get_env(:refmd, :federation_transport)
    prev_quotas = Application.get_env(:refmd, Quotas)

    Application.put_env(:refmd, Refmd.Federation,
      enabled: true,
      server_name: "alpha.test",
      delegate_server: "app.alpha.test:443",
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

      Application.put_env(:refmd, Quotas, prev_quotas || [])
      ServerKeyStore.clear_cache()
      HttpClient.clear_caches()
      RefmdWeb.Plugs.S2sAuth.clear_nonces()
    end)

    :ok
  end

  defp sign_s2s_conn(
         conn,
         peer_server,
         peer_key_id,
         peer_seed,
         method,
         path_and_query,
         raw_body,
         opts \\ []
       ) do
    ts = Keyword.get(opts, :ts, Refmd.Clock.now_ms())
    nonce = Keyword.get(opts, :nonce, :crypto.strong_rand_bytes(16))
    destination = Keyword.get(opts, :destination, Config.server_name())

    {:ok, sig} =
      Protocol.s2s_sign_request(
        peer_seed,
        peer_key_id,
        peer_server,
        destination,
        String.upcase(to_string(method)),
        path_and_query,
        ts,
        nonce,
        raw_body
      )

    header =
      ~s(Refmd-S2S origin="#{peer_server}",key_id="#{peer_key_id}",ts="#{ts}",nonce="#{Base.url_encode64(nonce, padding: false)}",sig="#{Base.url_encode64(sig, padding: false)}")

    conn
    |> put_req_header("authorization", header)
    |> put_req_header("accept", "application/json")
  end

  defp setup_remote_peer(peer_server) do
    {:ok, seed, pk} = Protocol.s2s_generate_signing_key()
    key_id = "ml-dsa-87:peer1"
    valid_until = Refmd.Clock.now_ms() + 7 * 24 * 60 * 60 * 1000
    {:ok, doc} = Protocol.server_key_document_sign(seed, peer_server, key_id, valid_until, [], [])
    {:ok, _} = ServerKeyStore.ingest_remote_document(peer_server, doc)
    %{server: peer_server, key_id: key_id, seed: seed, pk: pk, doc: doc}
  end

  defp create_bound_user(email, account_id) do
    {:ok, user} = Refmd.Accounts.register_without_password(email)
    {:ok, user} = Refmd.Accounts.bind_account(user, account_id)
    user
  end

  defp authed_conn(conn, user) do
    conn
    |> Phoenix.ConnTest.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
    |> put_req_header("sec-fetch-site", "same-origin")
    |> put_req_header("accept", "application/json")
  end

  describe "well-known discovery and server capabilities" do
    test "serves .well-known/refmd/server and client with CORS * and no COEP/CORP", %{conn: conn} do
      conn1 = get(conn, "/.well-known/refmd/server")
      assert json_response(conn1, 200) == %{"server" => "app.alpha.test:443"}
      assert get_resp_header(conn1, "access-control-allow-origin") == ["*"]
      assert get_resp_header(conn1, "cross-origin-embedder-policy") == []

      conn2 = get(build_conn(), "/.well-known/refmd/client")
      body = json_response(conn2, 200)
      assert body["server_name"] == "alpha.test"
      assert body["federation_enabled"] == true
      assert "dag_v2" in body["capabilities"]
      assert "federation_v1" in body["capabilities"]
      assert get_resp_header(conn2, "access-control-allow-origin") == ["*"]
    end

    test "GET /api/server advertises server_name, federation_enabled, and capabilities", %{
      conn: conn
    } do
      resp = conn |> get("/api/server") |> json_response(200)
      assert resp["server_name"] == "alpha.test"
      assert resp["federation_enabled"] == true
      assert "dag_v2" in resp["capabilities"]
    end

    test "GET /_refmd/key/v1/server serves a valid self-signed ServerKeyDocument and chains rotation",
         %{conn: conn} do
      resp = conn |> get("/_refmd/key/v1/server") |> json_response(200)
      assert resp["server_name"] == "alpha.test"
      doc1 = Base.decode64!(resp["document"])

      now_ms = Refmd.Clock.now_ms()

      assert {:ok, verified1} =
               Protocol.server_key_document_verify(doc1, "alpha.test", now_ms, nil)

      [{key_id_1, pk_1}] = verified1.verify_keys

      # Rotate local key and verify the new document chains cryptographically to pinned key 1.
      assert {:ok, rotated} = ServerKeyStore.rotate_local_key()
      assert rotated.key_id != key_id_1

      resp2 = build_conn() |> get("/_refmd/key/v1/server") |> json_response(200)
      doc2 = Base.decode64!(resp2["document"])

      assert {:ok, verified2} =
               Protocol.server_key_document_verify(doc2, "alpha.test", now_ms, {key_id_1, pk_1})

      assert Enum.any?(verified2.verify_keys, fn {id, _} -> id == rotated.key_id end)

      # Unrelated unchained key document must be rejected when pinned to key 1!
      {:ok, rogue_seed, _} = Protocol.s2s_generate_signing_key()

      {:ok, rogue_doc} =
        Protocol.server_key_document_sign(
          rogue_seed,
          "alpha.test",
          "ml-dsa-87:rogue",
          now_ms + 86_400_000,
          [],
          []
        )

      assert {:error, :invalid} =
               Protocol.server_key_document_verify(
                 rogue_doc,
                 "alpha.test",
                 now_ms,
                 {key_id_1, pk_1}
               )
    end
  end

  describe "S2sAuth plug security" do
    test "accepts valid ML-DSA-87 signed request, rejects replay, skew, tampered body, and denylisted peer" do
      peer = setup_remote_peer("beta.test")
      account_id = :crypto.strong_rand_bytes(16)
      user = create_bound_user("alice@alpha.test", account_id)
      assert {:ok, _} = Refmd.Federation.Accounts.claim_handle(user, "alice")

      path = "/_refmd/federation/v1/accounts/resolve?handle=%40alice%3Aalpha.test"
      nonce = :crypto.strong_rand_bytes(16)

      # 1. Valid signed request succeeds.
      conn1 =
        build_conn()
        |> sign_s2s_conn(peer.server, peer.key_id, peer.seed, :get, path, "", nonce: nonce)
        |> get(path)

      body = json_response(conn1, 200)
      assert body["handle"] == "@alice:alpha.test"
      assert body["home_server"] == "alpha.test"
      assert body["account"] == Base.url_encode64(account_id, padding: false)

      # 2. Exact nonce replay is rejected with 401.
      conn2 =
        build_conn()
        |> sign_s2s_conn(peer.server, peer.key_id, peer.seed, :get, path, "", nonce: nonce)
        |> get(path)

      assert json_response(conn2, 401) == %{"error" => "replayed"}

      # 3. Stale timestamp (>5 minutes) is rejected with 401.
      conn3 =
        build_conn()
        |> sign_s2s_conn(peer.server, peer.key_id, peer.seed, :get, path, "",
          ts: Refmd.Clock.now_ms() - 400_000
        )
        |> get(path)

      assert json_response(conn3, 401) == %{"error" => "unauthorized"}

      # 4. Wrong destination is rejected with 401 (prevents cross-server forwarding).
      conn4 =
        build_conn()
        |> sign_s2s_conn(peer.server, peer.key_id, peer.seed, :get, path, "",
          destination: "gamma.test"
        )
        |> get(path)

      assert json_response(conn4, 401) == %{"error" => "unauthorized"}

      # 5. Tampered POST body fails raw-body signature verification.
      ws_b64 = Base.url_encode64(:crypto.strong_rand_bytes(16), padding: false)
      post_path = "/_refmd/federation/v1/workspaces/#{ws_b64}/missing"
      signed_body = ~s({"known_heads":[],"limit":10})
      tampered_body = ~s({"known_heads":[],"limit":99})

      conn5 =
        build_conn()
        |> sign_s2s_conn(peer.server, peer.key_id, peer.seed, :post, post_path, signed_body)
        |> put_req_header("content-type", "application/json")
        |> post(post_path, tampered_body)

      assert json_response(conn5, 401) == %{"error" => "unauthorized"}

      # 6. Denylisted peer is rejected with 401.
      cfg = Application.get_env(:refmd, Refmd.Federation)
      Application.put_env(:refmd, Refmd.Federation, Keyword.put(cfg, :denylist, ["beta.test"]))

      conn6 =
        build_conn()
        |> sign_s2s_conn(peer.server, peer.key_id, peer.seed, :get, path, "")
        |> get(path)

      assert json_response(conn6, 401) == %{"error" => "unauthorized"}
    end

    test "non-member peer is forbidden from workspace state, missing, and transactions" do
      peer = setup_remote_peer("outsider.test")
      ws_b64 = Base.url_encode64(:crypto.strong_rand_bytes(16), padding: false)

      state_path = "/_refmd/federation/v1/workspaces/#{ws_b64}/state"

      conn1 =
        build_conn()
        |> sign_s2s_conn(peer.server, peer.key_id, peer.seed, :get, state_path, "")
        |> get(state_path)

      assert json_response(conn1, 403) == %{"error" => "forbidden"}

      txn_path = "/_refmd/federation/v1/transactions/txn-unauth-1"
      txn_body = Jason.encode!(%{workspace: ws_b64, objects: [], account_records: []})

      conn2 =
        build_conn()
        |> sign_s2s_conn(peer.server, peer.key_id, peer.seed, :put, txn_path, txn_body)
        |> put_req_header("content-type", "application/json")
        |> put(txn_path, txn_body)

      assert json_response(conn2, 403) == %{"error" => "forbidden"}
    end
  end

  describe "SSRF defense in HttpClient" do
    test "blocks private RFC 1918 and loopback targets when allow_loopback is false" do
      cfg = Application.get_env(:refmd, Refmd.Federation)
      Application.put_env(:refmd, Refmd.Federation, Keyword.put(cfg, :allow_loopback, false))

      private_resolver = fn _host, family ->
        case family do
          :inet -> {:ok, [{10, 0, 0, 5}]}
          :inet6 -> {:error, :nxdomain}
        end
      end

      assert {:error, {:blocked_ip, {10, 0, 0, 5}}} =
               HttpClient.unsigned_get("internal.example:8448", "/_refmd/key/v1/server",
                 resolver: private_resolver
               )

      loopback_resolver = fn _host, family ->
        case family do
          :inet -> {:ok, [{127, 0, 0, 1}]}
          :inet6 -> {:error, :nxdomain}
        end
      end

      assert {:error, {:blocked_ip, {127, 0, 0, 1}}} =
               HttpClient.unsigned_get("evil-local.example:8448", "/_refmd/key/v1/server",
                 resolver: loopback_resolver
               )
    end

    test "validates 1-hop .well-known delegation and rejects privileged ports or IP literals" do
      Application.put_env(:refmd, :federation_transport, fn
        :get, "good.example", "/.well-known/refmd/server", _headers, _body ->
          {:ok, %{status: 200, headers: [], body: ~s({"server":"app.good.example:443"})}}

        :get, "badport.example", "/.well-known/refmd/server", _headers, _body ->
          {:ok, %{status: 200, headers: [], body: ~s({"server":"app.badport.example:22"})}}

        :get, "ipliteral.example", "/.well-known/refmd/server", _headers, _body ->
          {:ok, %{status: 200, headers: [], body: ~s({"server":"127.0.0.1:443"})}}
      end)

      cfg = Application.get_env(:refmd, Refmd.Federation)
      Application.put_env(:refmd, Refmd.Federation, Keyword.put(cfg, :allow_loopback, false))

      assert {:ok, "app.good.example:443"} = HttpClient.resolve_server_target("good.example")

      # Invalid delegations fall back cleanly to the logical server name (never connect to port 22 or IP literal).
      assert {:ok, "badport.example"} = HttpClient.resolve_server_target("badport.example")
      assert {:ok, "ipliteral.example"} = HttpClient.resolve_server_target("ipliteral.example")
    end
  end

  describe "handle management and outbox delivery" do
    test "user can claim handle, duplicate returns 409, reserved returns 400", %{conn: conn} do
      u1 = create_bound_user("bob@alpha.test", :crypto.strong_rand_bytes(16))
      u2 = create_bound_user("carol@alpha.test", :crypto.strong_rand_bytes(16))

      resp =
        conn
        |> authed_conn(u1)
        |> post("/api/account/handle", %{"handle" => "Bob_1"})
        |> json_response(200)

      assert resp == %{"handle" => "bob_1", "full_handle" => "@bob_1:alpha.test"}

      # Reserved localpart rejected.
      assert build_conn()
             |> authed_conn(u2)
             |> post("/api/account/handle", %{"handle" => "admin"})
             |> json_response(400)

      # Taken handle returns 409.
      assert build_conn()
             |> authed_conn(u2)
             |> post("/api/account/handle", %{"handle" => "BOB_1"})
             |> json_response(409) == %{"error" => "handle_taken"}

      # GET returns current handle.
      info =
        build_conn()
        |> authed_conn(u1)
        |> get("/api/account/handle")
        |> json_response(200)

      assert info["full_handle"] == "@bob_1:alpha.test"
    end

    test "outbox delivers signed S2S transaction and deletes row on 200" do
      parent = self()

      Application.put_env(:refmd, :federation_transport, fn method, dest, path, headers, body ->
        send(parent, {:s2s_sent, method, dest, path, headers, body})
        {:ok, %{status: 200, headers: [], body: ~s({"accepted":1,"pending":0})}}
      end)

      ws = :crypto.strong_rand_bytes(16)
      Refmd.Federation.Sync.register_peer(ws, "beta.test:8448")

      Outbox.enqueue_workspace_objects(
        ws,
        [{ObjectType.authorization_entry_v2(), <<1, 2, 3>>}],
        nil
      )

      [outbox_id] =
        Repo.all(from(o in "federation_outbox", select: o.id))

      assert :ok = Outbox.deliver_by_id(outbox_id)

      assert_receive {:s2s_sent, :put, "beta.test:8448",
                      "/_refmd/federation/v1/transactions/" <> _, headers, body}

      assert Enum.any?(headers, fn {k, v} ->
               k == "authorization" and String.starts_with?(v, "Refmd-S2S origin=\"alpha.test\"")
             end)

      assert {:ok, %{"objects" => [%{"type" => 32}]}} = Jason.decode(body)
      assert Repo.all(from(o in "federation_outbox", select: o.id)) == []
    end
  end

  describe "WorkspaceChannel capability gate for v2 workspaces" do
    test "v1 client joining a v1 workspace succeeds without dag_v2 capability" do
      scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()
      owner = Base.decode64!(scenario["owner"])
      workspace = Base.decode64!(scenario["workspace"])
      [owner_creation, _member_creation, creation | _] = scenario["steps"]

      assert {:ok, _} =
               Scopes.submit(
                 :account,
                 owner,
                 Base.decode64!(owner_creation["submission"]),
                 owner
               )

      assert {:ok, _} =
               Scopes.submit(
                 :workspace,
                 workspace,
                 Base.decode64!(creation["submission"]),
                 owner
               )

      user = create_bound_user("v1owner@alpha.test", owner)
      ws_b64 = Base.url_encode64(workspace, padding: false)

      socket =
        socket(RefmdWeb.UserSocket, "user:#{user.id}", %{
          user_id: user.id,
          account: owner
        })

      assert {:ok, _, _socket} =
               subscribe_and_join(socket, RefmdWeb.WorkspaceChannel, "workspace:#{ws_b64}", %{
                 "after" => 0
               })
    end
  end
end
