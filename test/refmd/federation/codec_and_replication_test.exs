defmodule Refmd.Federation.FederationSuiteTest do
  use RefmdWeb.ConnCase, async: false
  use ExUnitProperties

  import Ecto.Query

  alias Refmd.Federation.{
    Accounts,
    Codec,
    Config,
    HttpClient,
    Invites,
    ServerKeyStore,
    Sync
  }

  alias Refmd.Federation.Sync.{Attachments, RemovalProofs, Replication}
  alias Refmd.{AccountsFixtures, Protocol, Repo, ScenarioFixtures}
  alias Refmd.Sync.{Objects, Quotas}

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})
    ScenarioFixtures.reset_scope_servers()
    File.rm_rf!(Application.fetch_env!(:refmd, Refmd.Storage)[:root])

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
      allow_loopback: true
    )

    ServerKeyStore.clear_cache()
    HttpClient.clear_caches()
    Refmd.Federation.S2sAuth.clear_nonces()
    :ets.delete_all_objects(Refmd.RateLimit)

    on_exit(fn ->
      Application.put_env(:refmd, Refmd.Federation, prev_fed || [])

      if prev_transport,
        do: Application.put_env(:refmd, :federation_transport, prev_transport),
        else: Application.delete_env(:refmd, :federation_transport)

      Application.put_env(:refmd, Quotas, prev_quotas || [])
      ServerKeyStore.clear_cache()
      HttpClient.clear_caches()
      Refmd.Federation.S2sAuth.clear_nonces()
    end)

    %{scenario: ScenarioFixtures.sync_scenario()}
  end

  defp setup_remote_peer(peer_server) do
    {:ok, seed, pk} = Protocol.s2s_generate_signing_key()
    key_id = "ml-dsa-87:peer1"
    valid_until = Refmd.Clock.now_ms() + 7 * 24 * 60 * 60 * 1000
    {:ok, doc} = Protocol.server_key_document_sign(seed, peer_server, key_id, valid_until, [], [])
    {:ok, _} = ServerKeyStore.ingest_remote_document(peer_server, doc)
    %{server: peer_server, key_id: key_id, seed: seed, pk: pk, doc: doc}
  end

  defp sign_s2s_conn(conn, peer, method, path_and_query, raw_body \\ "") do
    ts = Refmd.Clock.now_ms()
    nonce = :crypto.strong_rand_bytes(16)

    {:ok, sig} =
      Protocol.s2s_sign_request(
        peer.seed,
        peer.key_id,
        peer.server,
        Config.server_name(),
        String.upcase(to_string(method)),
        path_and_query,
        ts,
        nonce,
        raw_body
      )

    header =
      ~s(Refmd-S2S origin="#{peer.server}",key_id="#{peer.key_id}",ts="#{ts}",nonce="#{Base.url_encode64(nonce, padding: false)}",sig="#{Base.url_encode64(sig, padding: false)}")

    conn
    |> put_req_header("authorization", header)
    |> put_req_header("accept", "application/json")
  end

  defp authed_conn(conn, user) do
    conn
    |> Phoenix.ConnTest.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
    |> put_req_header("sec-fetch-site", "same-origin")
    |> put_req_header("accept", "application/json")
  end

  defp confirm_user!(user) do
    {:ok, user} = Refmd.Accounts.confirm_user(user, false)
    user
  end

  defp bootstrap_scenario(scenario, indices) do
    owner = Base.decode64!(scenario["owner"])

    for idx <- indices do
      {:ok, _} = ScenarioFixtures.submit_step(Enum.at(scenario["steps"], idx), owner)
    end

    %{
      owner: owner,
      member: Base.decode64!(scenario["member"]),
      workspace: Base.decode64!(scenario["workspace"]),
      resource: Base.decode64!(scenario["resource"])
    }
  end

  describe "Refmd.Federation.Codec BVA & StreamData" do
    test "enforces max count, non_empty, exact_bytes, base64 validity, and type checks" do
      assert {:ok, []} = Codec.decode_b64_list([])
      assert {:ok, [<<1, 2>>]} = Codec.decode_b64_list([Base.encode64(<<1, 2>>)])
      assert {:error, :invalid} = Codec.decode_b64_list("not-a-list")
      assert {:error, :invalid} = Codec.decode_b64_list([123])
      assert {:error, :invalid} = Codec.decode_b64_list(["!!!invalid!!!"])

      # max boundary: exact max allowed, max + 1 rejected
      items = [Base.encode64("a"), Base.encode64("b")]
      assert {:ok, ["a", "b"]} = Codec.decode_b64_list(items, max: 2)
      assert {:error, :invalid} = Codec.decode_b64_list(items, max: 1)

      # non_empty boundary
      assert {:ok, [""]} = Codec.decode_b64_list([""], non_empty: false)
      assert {:error, :invalid} = Codec.decode_b64_list([""], non_empty: true)

      # exact_bytes boundary (47, 48, 49)
      b47 = Base.encode64(:binary.copy(<<1>>, 47))
      b48 = Base.encode64(:binary.copy(<<1>>, 48))
      b49 = Base.encode64(:binary.copy(<<1>>, 49))
      assert {:error, :invalid} = Codec.decode_b64_list([b47], exact_bytes: 48)
      assert {:ok, [_]} = Codec.decode_b64_list([b48], exact_bytes: 48)
      assert {:error, :invalid} = Codec.decode_b64_list([b49], exact_bytes: 48)
    end

    property "decode_b64_list round-trips arbitrary binary lists within max" do
      check all(bins <- list_of(binary(min_length: 1, max_length: 32), max_length: 10)) do
        encoded = Enum.map(bins, &Base.encode64/1)
        assert {:ok, ^bins} = Codec.decode_b64_list(encoded, max: 10, non_empty: true)
      end
    end
  end

  describe "Refmd.Federation.Accounts handle, resolution, and remote account sync" do
    test "claims handles, checks availability, resolves local/remote handles, and ingests records",
         %{scenario: scenario} do
      %{owner: owner, member: member, workspace: workspace} =
        bootstrap_scenario(scenario, [0, 1, 2, 3])

      unbound = AccountsFixtures.user_fixture()
      alice = AccountsFixtures.bound_user_fixture(owner) |> confirm_user!()

      # Unbound user cannot claim handle, but can check availability
      assert {:error, :no_account} = Accounts.claim_handle(unbound, "alice")
      assert {:error, :invalid} = Accounts.claim_handle(alice, 123)
      assert {:error, :invalid} = Accounts.claim_handle(alice, "admin")
      assert {:error, :invalid} = Accounts.check_handle_available(alice, 123)
      assert {:error, :invalid} = Accounts.check_handle_available(alice, "admin")

      assert {:ok, %{available: true, handle: "alice", full_handle: "@alice:alpha.test"}} =
               Accounts.check_handle_available(unbound, "@Alice")

      assert {:ok, %{handle: "alice", full_handle: "@alice:alpha.test"}} =
               Accounts.claim_handle(alice, "Alice")

      # Own handle remains available to self, taken to others
      assert {:ok, %{available: true}} = Accounts.check_handle_available(alice, "alice")
      assert {:ok, %{available: false}} = Accounts.check_handle_available(unbound, "alice")

      # Duplicate claim returns :taken
      other =
        AccountsFixtures.bound_user_fixture(:crypto.strong_rand_bytes(16)) |> confirm_user!()

      assert {:error, :taken} = Accounts.claim_handle(other, "alice")

      # Local lookup and local_account?
      assert {:ok, %{id: id}} = Accounts.get_local_user_by_handle("ALICE")
      assert id == alice.id
      assert {:error, :not_found} = Accounts.get_local_user_by_handle("nobody")
      assert {:error, :not_found} = Accounts.get_local_user_by_handle(nil)

      assert Accounts.local_account?(owner)
      refute Accounts.local_account?(member)
      refute Accounts.local_account?("short")

      # records_visible_to_peer?
      assert Accounts.records_visible_to_peer?(owner, "beta.test")
      refute Accounts.records_visible_to_peer?(member, "beta.test")
      Sync.register_peer(workspace, "beta.test")
      assert Accounts.records_visible_to_peer?(member, "beta.test")
      refute Accounts.records_visible_to_peer?("bad", "beta.test")

      # Local handle resolution
      assert {:ok, %{account: ^owner, handle: "@alice:alpha.test", home_server: "alpha.test"}} =
               Accounts.resolve_handle("@Alice:Alpha.Test")

      assert {:error, :not_found} = Accounts.resolve_handle("@ghost:alpha.test")
      assert {:error, :invalid} = Accounts.resolve_handle("not-a-handle")

      # upsert_remote_account guards and persistence
      assert {:error, :local_account} = Accounts.upsert_remote_account(owner, "beta.test")
      assert {:error, :local_account} = Accounts.upsert_remote_account(member, "alpha.test")
      assert {:error, :local_account} = Accounts.upsert_remote_account(member, "127.0.0.1")
      assert :ok = Accounts.upsert_remote_account(member, "beta.test", "@bob:beta.test")
      assert Accounts.remote_home_server(member) == "beta.test"
      assert Accounts.remote_home_server(owner) == nil

      # ingest_account_records: empty ok, invalid record error, duplicate records no-op
      assert :ok = Accounts.ingest_account_records(member, [], "beta.test")

      assert {:error, :invalid_record} =
               Accounts.ingest_account_records(member, [<<1, 2, 3>>], "beta.test")

      member_recs_b64 = Accounts.export_account_records_b64(member)
      member_recs = Enum.map(member_recs_b64, &Base.decode64!/1)
      assert :ok = Accounts.ingest_account_records(member, member_recs, "beta.test")

      # Remote handle resolution via injected transport (200, 404, 500, and forbidden when disabled)
      remote_acct_b64 = ScenarioFixtures.id64(member)

      Application.put_env(:refmd, :federation_transport, fn
        :get,
        "beta.test:8448",
        "/_refmd/federation/v1/accounts/resolve?handle=%40bob%3Abeta.test%3A8448",
        _,
        _ ->
          body = JSON.encode!(%{account: remote_acct_b64, records: member_recs_b64})
          {:ok, %{status: 200, headers: [], body: body}}

        :get,
        "beta.test:8448",
        "/_refmd/federation/v1/accounts/resolve?handle=%40missing%3Abeta.test%3A8448",
        _,
        _ ->
          {:ok, %{status: 404, headers: [], body: ~s({"error":"not_found"})}}

        :get, "beta.test:8448", _, _, _ ->
          {:ok, %{status: 500, headers: [], body: ""}}
      end)

      assert {:ok, %{account: ^member, home_server: "beta.test:8448"}} =
               Accounts.resolve_handle("@bob:beta.test:8448", alice.id)

      assert {:error, :not_found} = Accounts.resolve_handle("@missing:beta.test:8448", alice.id)
      assert {:error, :remote_error} = Accounts.resolve_handle("@err:beta.test:8448", alice.id)

      # Rate limit on remote resolve (limit = 10 per 60s)
      rl_caller = "rl-caller-#{System.unique_integer([:positive])}"
      for _ <- 1..10, do: Accounts.resolve_handle("@missing:beta.test:8448", rl_caller)

      assert {:error, :rate_limited} =
               Accounts.resolve_handle("@missing:beta.test:8448", rl_caller)

      # Forbidden when federation disabled
      Application.put_env(:refmd, Refmd.Federation, enabled: false, server_name: "alpha.test")
      assert {:error, :forbidden} = Accounts.resolve_handle("@bob:beta.test:8448")
    end
  end

  describe "Refmd.Federation.ServerKeyStore.Remote fetch, DB fallback, rotation, and cooldown" do
    test "fetches remote key over transport, caches in ETS/DB, enforces cooldown, and rotates keys" do
      {:ok, seed1, pk1} = Protocol.s2s_generate_signing_key()
      {:ok, seed2, pk2} = Protocol.s2s_generate_signing_key()
      now = Refmd.Clock.now_ms()
      valid_until = now + 86_400_000

      {:ok, doc1} =
        Protocol.server_key_document_sign(seed1, "gamma.test:8448", "k1", valid_until, [], [])

      {:ok, doc2} =
        Protocol.server_key_document_sign(
          seed2,
          "gamma.test:8448",
          "k2",
          valid_until,
          [{"k1", pk1, now + 3_600_000}],
          [{"k1", seed1}]
        )

      Application.put_env(:refmd, :federation_transport, fn
        :get, "gamma.test:8448", "/_refmd/key/v1/server", _, _ ->
          {:ok, %{status: 200, headers: [], body: JSON.encode!(%{document: Base.encode64(doc1)})}}

        :get, "badjson.test:8448", "/_refmd/key/v1/server", _, _ ->
          {:ok, %{status: 200, headers: [], body: "not-json"}}

        :get, "err.test:8448", "/_refmd/key/v1/server", _, _ ->
          {:ok, %{status: 503, headers: [], body: ""}}
      end)

      # Fetches over HTTP and caches
      assert {:ok, ^pk1} = ServerKeyStore.fetch_remote_key("gamma.test:8448", "k1")

      # ETS clear falls back to PostgreSQL without HTTP call
      :ets.delete_all_objects(ServerKeyStore.ets_table())
      assert {:ok, ^pk1} = ServerKeyStore.fetch_remote_key("gamma.test:8448", "k1")

      # Unknown key within cooldown returns :unknown_key_id immediately
      assert {:error, :unknown_key_id} =
               ServerKeyStore.fetch_remote_key("gamma.test:8448", "unknown")

      # Attested key rotation persists new active key and old_verify_keys
      assert {:ok, _} = ServerKeyStore.ingest_remote_document("gamma.test:8448", doc2)
      assert {:ok, ^pk2} = ServerKeyStore.fetch_remote_key("gamma.test:8448", "k2")
      assert {:ok, ^pk1} = ServerKeyStore.fetch_remote_key("gamma.test:8448", "k1")

      # Invalid JSON and non-200 HTTP errors
      assert {:error, :invalid_key_document} =
               ServerKeyStore.fetch_remote_key("badjson.test:8448", "k1")

      assert {:error, {:key_fetch_failed, 503}} =
               ServerKeyStore.fetch_remote_key("err.test:8448", "k1")
    end
  end

  describe "Refmd.Federation.Sync.RemovalProofs" do
    test "persists 30-day removal proof and purges workspace when no active local members remain",
         %{
           scenario: scenario
         } do
      %{owner: owner, workspace: workspace} = bootstrap_scenario(scenario, [0, 1, 2, 3])
      owner_user = AccountsFixtures.bound_user_fixture(owner)

      # While owner is active locally, handle_last_local_member_left does NOT purge
      assert :ok = RemovalProofs.handle_last_local_member_left(workspace)
      assert Objects.exists?(:workspace, workspace)
      assert RemovalProofs.stored_removal_proof(workspace, owner) == nil

      # Disable the only local member -> enqueue via MaintenanceQueue & run via Retention Oban worker
      {:ok, _} = Refmd.Accounts.disable_user(owner_user)
      assert :ok = Refmd.Sync.MaintenanceQueue.schedule_last_local_member_left(workspace)

      ws_b64 = Base.url_encode64(workspace, padding: false)

      assert :ok =
               Refmd.Sync.Retention.perform(%Oban.Job{
                 args: %{"action" => "last_local_member_left", "workspace" => ws_b64}
               })

      assert :ok =
               Refmd.Sync.Retention.perform(%Oban.Job{
                 args: %{"action" => "last_local_member_left", "workspace" => "!!!bad!!!"}
               })

      refute Objects.exists?(:workspace, workspace)
      proof = RemovalProofs.stored_removal_proof(workspace, owner)
      assert %{entries: entries, accounts: accounts} = proof
      assert is_binary(entries) and byte_size(entries) > 0
      assert length(accounts) >= 1

      # Expired proof returns nil
      past = DateTime.add(DateTime.utc_now(), -60, :second)

      from(p in "removed_workspace_proofs", where: p.workspace == ^workspace)
      |> Repo.update_all(set: [expires_at: past])

      assert RemovalProofs.stored_removal_proof(workspace, owner) == nil
    end
  end

  describe "Refmd.Federation.Config policy & defaults" do
    test "evaluates server_name, delegate_server, allowlist/denylist, capabilities, and peer_allowed?" do
      Application.put_env(:refmd, Refmd.Federation,
        enabled: true,
        server_name: "alpha.test",
        allowlist: ["beta.test", "gamma.test:8448"],
        denylist: ["blocked.test"],
        allowed_cidrs: ["10.0.0.0/8"],
        allow_loopback: false
      )

      assert Config.enabled?()
      assert Config.server_name() == "alpha.test"
      assert is_binary(Config.delegate_server())
      refute Config.allow_loopback?()
      assert Config.allowed_cidrs() == ["10.0.0.0/8"]
      assert "federation_v1" in Config.capabilities()

      assert Config.peer_allowed?("beta.test")
      assert Config.peer_allowed?("GAMMA.TEST:8448")
      refute Config.peer_allowed?("")
      refute Config.peer_allowed?("alpha.test")
      refute Config.peer_allowed?("127.0.0.1")
      refute Config.peer_allowed?("blocked.test")
      refute Config.peer_allowed?("not-in-allowlist.test")
      refute Config.peer_allowed?(nil)

      Application.put_env(:refmd, Refmd.Federation, enabled: false)
      assert Config.capabilities() == ["dag_v2"]
      assert is_binary(Config.server_name())
      assert is_binary(Config.delegate_server())
    end
  end

  describe "Refmd.Federation.Outbox enqueue and delivery state transitions" do
    test "handles empty/valid enqueue, 200 delete, 403 permanent drop, and 500 retry backoff", %{
      scenario: scenario
    } do
      %{owner: owner, workspace: workspace} = bootstrap_scenario(scenario, [0, 1, 2, 3])
      alias Refmd.Federation.Outbox

      assert :ok = Outbox.enqueue_workspace_objects(workspace, [])
      assert :ok = Outbox.enqueue_account_records(owner, [])

      Sync.register_peer(workspace, "beta.test:8448")

      assert :ok =
               Outbox.enqueue_workspace_objects(workspace, [{25, <<1, 2, 3>>}], nil, [
                 "gamma.test:8448"
               ])

      assert :ok = Outbox.enqueue_account_records(owner, [<<1, 2, 3>>])

      rows =
        Repo.all(from(o in "federation_outbox", select: {o.id, o.destination}, order_by: o.id))

      assert length(rows) >= 2
      [{id1, _}, {id2, _} | _] = rows

      # Missing row returns :ok
      assert :ok = Outbox.deliver_by_id(-999_999)

      # 403 permanent rejection deletes outbox row and returns :ok
      Application.put_env(:refmd, :federation_transport, fn :put, _, _, _, _ ->
        {:ok, %{status: 403, headers: [], body: ""}}
      end)

      assert :ok = Outbox.deliver_by_id(id1)
      refute Repo.exists?(from(o in "federation_outbox", where: o.id == ^id1))

      # 500 transient failure increments attempts, schedules backoff, and returns {:error, _}
      Application.put_env(:refmd, :federation_transport, fn :put, _, _, _, _ ->
        {:ok, %{status: 500, headers: [], body: "err"}}
      end)

      assert {:error, _} = Outbox.deliver_by_id(id2)

      assert Repo.one(from(o in "federation_outbox", where: o.id == ^id2, select: o.attempts)) ==
               1

      # Final Oban attempt deletes the row on error
      job = %Oban.Job{args: %{"outbox_id" => id2}, attempt: 8, max_attempts: 8}
      assert {:error, _} = Outbox.perform(job)
      refute Repo.exists?(from(o in "federation_outbox", where: o.id == ^id2))
    end
  end

  describe "Refmd.Federation.Sync.Attachments" do
    test "fetches, verifies against manifest, and caches remote chunks; rejects tampered/over-quota/failed chunks",
         %{scenario: scenario} do
      %{owner: owner, workspace: workspace, resource: resource} =
        bootstrap_scenario(scenario, [0, 1, 2, 3, 4, 5])

      att_fixture = scenario["attachment"]
      att_id = Base.decode64!(att_fixture["id"])
      [chunk_b64] = att_fixture["chunks"]
      chunk_bytes = Base.decode64!(chunk_b64)
      manifest_sub = Base.decode64!(att_fixture["submission"])

      # Missing manifest -> :not_found
      assert {:error, :not_found} = Attachments.fetch_remote_chunk(workspace, att_id, 0)

      # Upload chunk + submit manifest so manifest is stored in workspace, then remove local chunk
      assert :ok = Refmd.Sync.Attachments.put_chunk(workspace, att_id, 0, chunk_bytes, owner)
      assert {:ok, _} = Refmd.Sync.Scopes.submit(:workspace, workspace, manifest_sub, owner)

      Refmd.Storage.delete(Refmd.Storage.chunk_key(workspace, att_id, 0))
      from(c in "attachment_chunks", where: c.workspace == ^workspace) |> Repo.delete_all()

      # Even before chunks are cached locally, a guest covering the manifest's resource
      # must be authorized by guest_may_read? so AttachmentController.guest_get_chunk
      # can fetch the uncached federated chunk on demand.
      guest_cert = :crypto.strong_rand_bytes(48)

      assert Refmd.Sync.Attachments.guest_may_read?(
               workspace,
               MapSet.new([resource]),
               guest_cert,
               att_id
             )

      refute Refmd.Sync.Attachments.guest_may_read?(
               workspace,
               MapSet.new([:crypto.strong_rand_bytes(16)]),
               guest_cert,
               att_id
             )

      # No peers registered -> :not_found
      assert {:error, :not_found} = Attachments.fetch_remote_chunk(workspace, att_id, 0)

      Sync.register_peer(workspace, "beta.test:8448")

      # Tampered chunk fails manifest verification -> :not_found
      Application.put_env(:refmd, :federation_transport, fn :get, "beta.test:8448", _, _, _ ->
        {:ok, %{status: 200, headers: [], body: "tampered-bytes"}}
      end)

      assert {:error, :not_found} = Attachments.fetch_remote_chunk(workspace, att_id, 0)

      # Quota exceeded rejects caching -> :not_found
      Application.put_env(:refmd, Quotas, workspace_bytes: 1)

      Application.put_env(:refmd, :federation_transport, fn :get, "beta.test:8448", _, _, _ ->
        {:ok, %{status: 200, headers: [], body: chunk_bytes}}
      end)

      assert {:error, :not_found} = Attachments.fetch_remote_chunk(workspace, att_id, 0)
      Application.put_env(:refmd, Quotas, [])

      # Valid chunk passes manifest verification, caches locally, and returns bytes
      assert {:ok, ^chunk_bytes} = Attachments.fetch_remote_chunk(workspace, att_id, 0)
      assert {:ok, ^chunk_bytes} = Refmd.Sync.Attachments.get_chunk(workspace, att_id, 0)

      # Disabled federation -> :not_found
      Application.put_env(:refmd, Refmd.Federation, enabled: false, server_name: "alpha.test")
      assert {:error, :not_found} = Attachments.fetch_remote_chunk(workspace, att_id, 0)
    end
  end

  describe "Refmd.Federation.Sync.Replication & FederationController" do
    test "exports state/missing, imports join state, handles transactions, and backfills", %{
      conn: conn,
      scenario: scenario
    } do
      %{owner: owner, member: member, workspace: workspace} =
        bootstrap_scenario(scenario, [0, 1, 2, 3, 4, 5])

      peer = setup_remote_peer("beta.test:8448")
      ws64 = ScenarioFixtures.id64(workspace)

      # Submit a non-DAG Snapshot object too so paginated join-state export/import
      # proves BOTH DAG and non-DAG objects converge across truncated pages!
      snapshot_sub = Base.decode64!(scenario["snapshot"])
      {:ok, _} = Refmd.Sync.Scopes.submit(:workspace, workspace, snapshot_sub, member)
      {:ok, [{snapshot_type, snapshot_bytes}]} = Refmd.Sync.Codec.decode_submission(snapshot_sub)

      # export_state for existing & missing workspace
      assert {:ok, exported} = Replication.export_state(workspace)
      assert exported["workspace"] == ws64
      assert is_list(exported["objects"]) and length(exported["objects"]) >= 3
      assert exported["truncated"] == false
      assert {:error, :not_found} = Replication.export_state(:crypto.strong_rand_bytes(16))

      # Paginate export_state with a small limit (2 objects per page) so truncated == true
      assert {:ok, page1} = Replication.export_state(workspace, limit: 2)
      assert page1["truncated"] == true
      assert is_integer(page1["next_after"]) and page1["next_after"] > 0
      assert length(page1["objects"]) == 2

      # Pre-build remaining pages before resetting local workspace state
      remaining_pages =
        Stream.unfold(page1["next_after"], fn
          nil ->
            nil

          cursor ->
            {:ok, page} = Replication.export_state(workspace, after: cursor, limit: 2)
            next = if page["truncated"], do: page["next_after"], else: nil
            {{cursor, page}, next}
        end)
        |> Map.new()

      assert map_size(remaining_pages) >= 1

      # export_missing for existing & missing workspace
      assert {:ok, %{"objects" => missing_objs, "accounts" => _}} =
               Replication.export_missing(workspace, [], 50)

      assert is_list(missing_objs)

      assert {:error, :not_found} =
               Replication.export_missing(:crypto.strong_rand_bytes(16), [], 10)

      # import_join_state invalid payload
      assert {:error, :invalid_join_state} =
               Replication.import_join_state(workspace, peer.server, %{})

      # Wipe local workspace objects + scope so import_join_state must reconstruct
      # 100% of DAG and non-DAG objects via cursor-paginated GET /state?after=<cursor>!
      ScenarioFixtures.reset_scope_servers()

      from(o in "objects", where: o.scope_kind == "workspace" and o.scope_id == ^workspace)
      |> Repo.delete_all()

      from(s in "scopes", where: s.kind == "workspace" and s.scope_id == ^workspace)
      |> Repo.delete_all()

      from(c in "scope_checkpoints",
        where: c.scope_kind == "workspace" and c.scope_id == ^workspace
      )
      |> Repo.delete_all()

      state_prefix = "/_refmd/federation/v1/workspaces/#{ws64}/state?after="
      test_pid = self()

      Application.put_env(:refmd, :federation_transport, fn
        :get, "beta.test:8448", ^state_prefix <> cursor_str, _, _ ->
          cursor = String.to_integer(cursor_str)
          page = Map.fetch!(remaining_pages, cursor)
          send(test_pid, {:state_page_fetched, cursor})
          {:ok, %{status: 200, headers: [], body: JSON.encode!(page)}}

        :post, "beta.test:8448", "/_refmd/federation/v1/workspaces/" <> _, _, _ ->
          {:ok,
           %{status: 200, headers: [], body: JSON.encode!(%{"objects" => [], "accounts" => []})}}

        _, _, _, _, _ ->
          {:ok, %{status: 500, headers: [], body: ""}}
      end)

      assert :ok =
               Replication.import_join_state(
                 workspace,
                 peer.server,
                 Map.put(page1, "peers", ["gamma.test:8448", "alpha.test"])
               )

      assert_received {:state_page_fetched, _}
      assert peer.server in Sync.list_peers(workspace)
      assert "gamma.test:8448" in Sync.list_peers(workspace)

      # Verify full convergence: Scopes.view is valid AND the non-DAG snapshot object was imported!
      {:ok, converged_view} = Refmd.Sync.Scopes.view(:workspace, workspace)
      assert converged_view != nil

      assert Repo.exists?(
               from(o in "objects",
                 where:
                   o.scope_kind == "workspace" and o.scope_id == ^workspace and
                     o.object_type == ^snapshot_type and o.bytes == ^snapshot_bytes,
                 select: 1
               )
             )

      # Authorize peer via remote_accounts routing for member
      assert :ok = Accounts.upsert_remote_account(member, peer.server)
      assert Sync.authorized_peer?(workspace, peer.server)

      # receive_transaction: invalid payloads, unauthorized peer, bad objects, and non-empty object fallback
      assert {:error, :invalid} = Replication.receive_transaction(peer.server, "t1", "bad")

      assert {:error, :invalid} =
               Replication.receive_transaction(peer.server, "t1", %{"workspace" => 123})

      assert {:error, :invalid_objects} =
               Replication.receive_transaction(peer.server, "t1", %{
                 "workspace" => ws64,
                 "objects" => [%{"type" => "bad"}]
               })

      assert {:error, :too_many_objects} =
               Replication.receive_transaction(peer.server, "t1", %{
                 "workspace" => ws64,
                 "objects" =>
                   List.duplicate(%{"type" => 25, "bytes" => Base.encode64(<<1>>)}, 201)
               })

      assert {:error, :forbidden} =
               Replication.receive_transaction("other.test:8448", "t1", %{"workspace" => ws64})

      assert {:ok, %{accepted: 0, pending: 0}} =
               Replication.receive_transaction(peer.server, "t1", %{
                 "workspace" => ws64,
                 "objects" => []
               })

      # Non-empty transaction with invalid object must NOT be swallowed into 200 OK
      assert {:error, :invalid} =
               Replication.receive_transaction(peer.server, "t1b", %{
                 "workspace" => ws64,
                 "objects" => [%{"type" => 25, "bytes" => Base.encode64(<<1, 2, 3>>)}]
               })

      invalid_txn_path = "/_refmd/federation/v1/transactions/tx-invalid-obj"

      invalid_txn_body =
        JSON.encode!(%{
          "workspace" => ws64,
          "objects" => [%{"type" => 25, "bytes" => Base.encode64(<<1, 2, 3>>)}]
        })

      assert build_conn()
             |> sign_s2s_conn(peer, :put, invalid_txn_path, invalid_txn_body)
             |> put_req_header("content-type", "application/json")
             |> put(invalid_txn_path, invalid_txn_body)
             |> json_response(400) == %{"error" => "invalid"}

      # Account-records-only transaction (priority_only): forbidden for unknown origin, ok for peer
      member_recs = Accounts.export_account_records_b64(member)

      acct_payload = %{
        "account_records" => [
          %{"account" => ScenarioFixtures.id64(member), "records" => member_recs}
        ]
      }

      assert {:error, :invalid_account_records} =
               Replication.receive_transaction("other.test:8448", "t2", acct_payload)

      assert {:ok, %{accepted: 0, pending: 0}} =
               Replication.receive_transaction(peer.server, "t3", acct_payload)

      # backfill_from_peer via injected transport (200 and error)
      assert :ok = Replication.backfill_from_peer(workspace, peer.server)

      assert {:error, :backfill_failed} =
               Replication.backfill_from_peer(:crypto.strong_rand_bytes(16), peer.server)

      # handle_join error paths (invalid payload, local account forbidden, invalid entry)
      assert {:error, :invalid} = Replication.handle_join(peer.server, workspace, %{})

      _local_owner = AccountsFixtures.bound_user_fixture(owner)

      assert {:error, :forbidden} =
               Replication.handle_join(peer.server, workspace, %{
                 "accept_entry" => Base.encode64(<<1>>),
                 "account" => ScenarioFixtures.id64(owner),
                 "account_records" => []
               })

      assert {:error, :invalid} =
               Replication.handle_join(peer.server, workspace, %{
                 "accept_entry" => Base.encode64(<<1>>),
                 "account" => ScenarioFixtures.id64(member),
                 "account_records" => []
               })

      # FederationController HTTP endpoints
      # 1. GET /_refmd/federation/v1/workspaces/:ws/state -> 200 for authorized peer, supports ?after=, 400 bad id, 403 unauthorized
      state_path = "/_refmd/federation/v1/workspaces/#{ws64}/state"

      full_state_resp =
        conn
        |> sign_s2s_conn(peer, :get, state_path)
        |> get(state_path)
        |> json_response(200)

      assert full_state_resp["workspace"] == ws64

      after_state_path = "/_refmd/federation/v1/workspaces/#{ws64}/state?after=1"

      after_state_resp =
        build_conn()
        |> sign_s2s_conn(peer, :get, after_state_path)
        |> get(after_state_path)
        |> json_response(200)

      assert length(after_state_resp["objects"]) == length(full_state_resp["objects"]) - 1

      bad_state_path = "/_refmd/federation/v1/workspaces/not-an-id/state"

      assert build_conn()
             |> sign_s2s_conn(peer, :get, bad_state_path)
             |> get(bad_state_path)
             |> json_response(400)

      # 2. POST /_refmd/federation/v1/workspaces/:ws/missing -> 200
      missing_path = "/_refmd/federation/v1/workspaces/#{ws64}/missing"
      missing_body = JSON.encode!(%{"known_heads" => [], "limit" => 10})

      assert build_conn()
             |> sign_s2s_conn(peer, :post, missing_path, missing_body)
             |> put_req_header("content-type", "application/json")
             |> post(missing_path, missing_body)
             |> json_response(200)
             |> Map.has_key?("objects")

      # 3. PUT /_refmd/federation/v1/transactions/:txn_id -> 200
      txn_path = "/_refmd/federation/v1/transactions/tx-1"
      txn_body = JSON.encode!(%{"workspace" => ws64, "objects" => []})

      assert build_conn()
             |> sign_s2s_conn(peer, :put, txn_path, txn_body)
             |> put_req_header("content-type", "application/json")
             |> put(txn_path, txn_body)
             |> json_response(200) == %{"accepted" => 0, "pending" => 0}

      # 4. GET /_refmd/federation/v1/accounts/:account/records -> 200 for visible, 404 for unknown
      rec_path = "/_refmd/federation/v1/accounts/#{ScenarioFixtures.id64(member)}/records?from=0"

      assert build_conn()
             |> sign_s2s_conn(peer, :get, rec_path)
             |> get(rec_path)
             |> json_response(200)
             |> Map.has_key?("records")

      # 5. GET /_refmd/federation/v1/workspaces/:ws/attachments/:att/chunks/:idx -> 404 & 200
      att = :crypto.strong_rand_bytes(16)
      att64 = ScenarioFixtures.id64(att)
      chunk_path = "/_refmd/federation/v1/workspaces/#{ws64}/attachments/#{att64}/chunks/0"

      assert build_conn()
             |> sign_s2s_conn(peer, :get, chunk_path)
             |> get(chunk_path)
             |> json_response(404)

      assert :ok = Refmd.Sync.Attachments.put_chunk(workspace, att, 0, "chunk-bytes", owner)

      resp =
        build_conn()
        |> sign_s2s_conn(peer, :get, chunk_path)
        |> get(chunk_path)

      assert resp.status == 200
      assert resp.resp_body == "chunk-bytes"

      # 6. POST /_refmd/federation/v1/invites/:ws & join -> 400 on invalid payload
      inv_path = "/_refmd/federation/v1/invites/#{ws64}"

      assert build_conn()
             |> sign_s2s_conn(peer, :post, inv_path, "{}")
             |> put_req_header("content-type", "application/json")
             |> post(inv_path, "{}")
             |> json_response(400)

      join_path = "/_refmd/federation/v1/workspaces/#{ws64}/join"

      assert build_conn()
             |> sign_s2s_conn(peer, :post, join_path, "{}")
             |> put_req_header("content-type", "application/json")
             |> post(join_path, "{}")
             |> json_response(400)
    end
  end

  describe "Refmd.Federation.Invites & FederatedInviteController lifecycle" do
    test "lists, declines, and validates invite endpoints and error paths", %{
      conn: conn,
      scenario: scenario
    } do
      %{owner: owner, member: member, workspace: workspace} =
        bootstrap_scenario(scenario, [0, 1, 2, 3])

      owner_user = AccountsFixtures.bound_user_fixture(owner) |> confirm_user!()
      member_user = AccountsFixtures.bound_user_fixture(member) |> confirm_user!()
      unbound = AccountsFixtures.user_fixture()

      # Topic format
      assert String.starts_with?(Invites.topic(member), "federated_invites:")

      # Insert one pending invite and one expired invite directly to test list_pending & decline & controller index/decline/accept
      now = DateTime.utc_now()
      pending_id = Ecto.UUID.bingenerate()
      expired_id = Ecto.UUID.bingenerate()

      Repo.insert_all("federated_invites", [
        %{
          id: pending_id,
          invite_hash: :crypto.strong_rand_bytes(48),
          workspace: workspace,
          invitee_account: member,
          inviter_account: owner,
          inviter_server: "beta.test:8448",
          role: :crypto.strong_rand_bytes(16),
          raw_invite: <<1, 2, 3>>,
          expires_at: DateTime.add(now, 3600, :second),
          status: "pending",
          inserted_at: now,
          updated_at: now
        },
        %{
          id: expired_id,
          invite_hash: :crypto.strong_rand_bytes(48),
          workspace: workspace,
          invitee_account: member,
          inviter_account: owner,
          inviter_server: "beta.test:8448",
          role: :crypto.strong_rand_bytes(16),
          raw_invite: <<4, 5, 6>>,
          expires_at: DateTime.add(now, -60, :second),
          status: "pending",
          inserted_at: now,
          updated_at: now
        }
      ])

      pending_uuid = Ecto.UUID.cast!(pending_id)

      # GET /api/federated-invites lists only unexpired pending invites
      %{"invites" => [listed]} =
        conn
        |> authed_conn(member_user)
        |> get("/api/federated-invites")
        |> json_response(200)

      assert listed["id"] == pending_uuid
      assert listed["inviter_server"] == "beta.test:8448"

      # Unbound user gets empty list
      assert build_conn()
             |> authed_conn(unbound)
             |> get("/api/federated-invites")
             |> json_response(200) == %{"invites" => []}

      # POST /api/federated-invites/:id/accept with invalid entry returns 400; missing params 400
      assert build_conn()
             |> authed_conn(member_user)
             |> post("/api/federated-invites/#{pending_uuid}/accept", %{
               "accept_entry" => Base.encode64(<<1, 2, 3>>)
             })
             |> json_response(400)

      assert build_conn()
             |> authed_conn(member_user)
             |> post("/api/federated-invites/#{pending_uuid}/accept", %{})
             |> json_response(400)

      # POST /api/federated-invites/:id/decline transitions pending -> declined (204), second decline -> 404
      assert build_conn()
             |> authed_conn(member_user)
             |> post("/api/federated-invites/#{pending_uuid}/decline")
             |> response(204)

      assert build_conn()
             |> authed_conn(member_user)
             |> post("/api/federated-invites/#{pending_uuid}/decline")
             |> json_response(404)

      # Decline with invalid UUID -> :not_found
      assert {:error, :not_found} = Invites.decline("not-a-uuid", member)
      assert {:error, :not_found} = Invites.accept(Ecto.UUID.generate(), member, <<1>>)

      # POST /api/federated-invites (create) validation & error paths
      assert build_conn()
             |> authed_conn(owner_user)
             |> post("/api/federated-invites", %{})
             |> json_response(400)

      assert build_conn()
             |> authed_conn(owner_user)
             |> post("/api/federated-invites", %{
               "workspace" => ScenarioFixtures.id64(workspace),
               "invitee_server" => "beta.test:8448",
               "invite" => Base.encode64(<<1, 2, 3>>)
             })
             |> json_response(400)

      # Handle endpoints: GET /api/account/handle, POST /api/account/handle (200, 400, 409, 422)
      assert build_conn()
             |> authed_conn(owner_user)
             |> get("/api/account/handle")
             |> json_response(200)
             |> Map.fetch!("server_name") == "alpha.test"

      assert build_conn()
             |> authed_conn(unbound)
             |> post("/api/account/handle", %{"handle" => "freshname"})
             |> json_response(422)

      assert build_conn()
             |> authed_conn(owner_user)
             |> post("/api/account/handle", %{"handle" => "ownerhandle"})
             |> json_response(200)
             |> Map.fetch!("handle") == "ownerhandle"

      assert build_conn()
             |> authed_conn(member_user)
             |> post("/api/account/handle", %{"handle" => "ownerhandle"})
             |> json_response(409)

      assert build_conn()
             |> authed_conn(owner_user)
             |> post("/api/account/handle", %{})
             |> json_response(400)

      # receive_invite error paths
      assert {:error, :invalid} = Invites.receive_invite("beta.test:8448", workspace, %{})

      assert {:error, :invalid} =
               Invites.receive_invite("beta.test:8448", workspace, %{
                 "invite" => Base.encode64(<<1>>),
                 "inviter_account" => ScenarioFixtures.id64(owner),
                 "inviter_records" => []
               })
    end
  end
end
