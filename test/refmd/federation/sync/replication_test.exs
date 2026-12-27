defmodule Refmd.Federation.Sync.ReplicationTest do
  use RefmdWeb.ConnCase, async: false

  import Ecto.Query

  alias Refmd.{AccountsFixtures, Protocol, Repo, ScenarioFixtures}
  alias Refmd.Federation.{Accounts, Config, HttpClient, ServerKeyStore, Sync}
  alias Refmd.Federation.Sync.{Attachments, RemovalProofs, Replication}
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
      ScenarioFixtures.reset_scope_servers()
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

  test "RemovalProofs persists 30-day removal proof and purges workspace when no active local members remain",
       %{scenario: scenario} do
    %{owner: owner, workspace: workspace} = bootstrap_scenario(scenario, [0, 1, 2, 3])
    owner_user = AccountsFixtures.bound_user_fixture(owner)

    assert :ok = RemovalProofs.handle_last_local_member_left(workspace)
    assert Objects.exists?(:workspace, workspace)
    assert RemovalProofs.stored_removal_proof(workspace, owner) == nil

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

    past = DateTime.add(DateTime.utc_now(), -60, :second)

    from(p in "removed_workspace_proofs", where: p.workspace == ^workspace)
    |> Repo.update_all(set: [expires_at: past])

    assert RemovalProofs.stored_removal_proof(workspace, owner) == nil
  end

  test "Attachments fetches, verifies against manifest, caches remote chunks, and rejects tampered or over-quota chunks",
       %{scenario: scenario} do
    %{owner: owner, workspace: workspace, resource: resource} =
      bootstrap_scenario(scenario, [0, 1, 2, 3, 4, 5])

    att_fixture = scenario["attachment"]
    att_id = Base.decode64!(att_fixture["id"])
    [chunk_b64] = att_fixture["chunks"]
    chunk_bytes = Base.decode64!(chunk_b64)
    manifest_sub = Base.decode64!(att_fixture["submission"])

    assert {:error, :not_found} = Attachments.fetch_remote_chunk(workspace, att_id, 0)

    assert :ok = Refmd.Sync.Attachments.put_chunk(workspace, att_id, 0, chunk_bytes, owner)
    assert {:ok, _} = Refmd.Sync.Scopes.submit(:workspace, workspace, manifest_sub, owner)

    Refmd.Storage.delete(Refmd.Storage.chunk_key(workspace, att_id, 0))
    from(c in "attachment_chunks", where: c.workspace == ^workspace) |> Repo.delete_all()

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

    assert {:error, :not_found} = Attachments.fetch_remote_chunk(workspace, att_id, 0)

    Sync.register_peer(workspace, "beta.test:8448")

    Application.put_env(:refmd, :federation_transport, fn :get, "beta.test:8448", _, _, _ ->
      {:ok, %{status: 200, headers: [], body: "tampered-bytes"}}
    end)

    assert {:error, :not_found} = Attachments.fetch_remote_chunk(workspace, att_id, 0)

    Application.put_env(:refmd, Quotas, workspace_bytes: 1)

    Application.put_env(:refmd, :federation_transport, fn :get, "beta.test:8448", _, _, _ ->
      {:ok, %{status: 200, headers: [], body: chunk_bytes}}
    end)

    assert {:error, :not_found} = Attachments.fetch_remote_chunk(workspace, att_id, 0)
    Application.put_env(:refmd, Quotas, [])

    assert {:ok, ^chunk_bytes} = Attachments.fetch_remote_chunk(workspace, att_id, 0)
    assert {:ok, ^chunk_bytes} = Refmd.Sync.Attachments.get_chunk(workspace, att_id, 0)

    Application.put_env(:refmd, Refmd.Federation, enabled: false, server_name: "alpha.test")
    assert {:error, :not_found} = Attachments.fetch_remote_chunk(workspace, att_id, 0)
  end

  test "exports state/missing, imports paginated join state, handles transactions, and validates FederationController endpoints",
       %{conn: conn, scenario: scenario} do
    %{owner: owner, member: member, workspace: workspace} =
      bootstrap_scenario(scenario, [0, 1, 2, 3, 4, 5])

    peer = setup_remote_peer("beta.test:8448")
    ws64 = ScenarioFixtures.id64(workspace)

    snapshot_sub = Base.decode64!(scenario["snapshot"])
    {:ok, _} = Refmd.Sync.Scopes.submit(:workspace, workspace, snapshot_sub, member)
    {:ok, [{snapshot_type, snapshot_bytes}]} = Refmd.Sync.Codec.decode_submission(snapshot_sub)

    assert {:ok, exported} = Replication.export_state(workspace)
    assert exported["workspace"] == ws64
    assert is_list(exported["objects"]) and length(exported["objects"]) >= 3
    assert exported["truncated"] == false
    assert {:error, :not_found} = Replication.export_state(:crypto.strong_rand_bytes(16))

    assert {:ok, page1} = Replication.export_state(workspace, limit: 2)
    assert page1["truncated"] == true
    assert is_integer(page1["next_after"]) and page1["next_after"] > 0
    assert length(page1["objects"]) == 2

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

    # export_missing reports truncated == false when all fit, and truncated == true when capped
    assert {:ok, %{"objects" => missing_all, "truncated" => false}} =
             Replication.export_missing(workspace, [], 50)

    assert length(missing_all) >= 2

    assert {:ok, %{"objects" => missing_one, "truncated" => true}} =
             Replication.export_missing(workspace, [], 1)

    assert length(missing_one) == 1

    assert {:error, :not_found} =
             Replication.export_missing(:crypto.strong_rand_bytes(16), [], 10)

    assert {:error, :invalid_join_state} =
             Replication.import_join_state(workspace, peer.server, %{})

    # truncated == true without valid positive next_after must fail with :invalid_join_state
    assert {:error, :invalid_join_state} =
             Replication.import_join_state(workspace, peer.server, %{
               "objects" => [],
               "accounts" => [],
               "truncated" => true
             })

    assert {:error, :invalid_join_state} =
             Replication.import_join_state(workspace, peer.server, %{
               "objects" => [],
               "accounts" => [],
               "truncated" => true,
               "next_after" => 0
             })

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

    # Non-advancing cursor from broken peer returns {:error, :invalid_join_state}
    Application.put_env(:refmd, :federation_transport, fn
      :get, "beta.test:8448", ^state_prefix <> cursor_str, _, _ ->
        cursor = String.to_integer(cursor_str)

        {:ok,
         %{
           status: 200,
           headers: [],
           body:
             JSON.encode!(%{
               "objects" => [],
               "accounts" => [],
               "truncated" => true,
               "next_after" => cursor
             })
         }}

      _, _, _, _, _ ->
        {:ok, %{status: 500, headers: [], body: ""}}
    end)

    assert {:error, :invalid_join_state} =
             Replication.import_join_state(workspace, peer.server, page1)

    # Advancing cursor exceeding @max_state_pages returns {:error, :state_truncated}
    Application.put_env(:refmd, :federation_transport, fn
      :get, "beta.test:8448", ^state_prefix <> cursor_str, _, _ ->
        cursor = String.to_integer(cursor_str)

        {:ok,
         %{
           status: 200,
           headers: [],
           body:
             JSON.encode!(%{
               "objects" => [],
               "accounts" => [],
               "truncated" => true,
               "next_after" => cursor + 1
             })
         }}

      _, _, _, _, _ ->
        {:ok, %{status: 500, headers: [], body: ""}}
    end)

    assert {:error, :state_truncated} =
             Replication.import_join_state(workspace, peer.server, page1)

    # Clean wipe before valid paginated join-state import
    ScenarioFixtures.reset_scope_servers()

    from(o in "objects", where: o.scope_kind == "workspace" and o.scope_id == ^workspace)
    |> Repo.delete_all()

    from(s in "scopes", where: s.kind == "workspace" and s.scope_id == ^workspace)
    |> Repo.delete_all()

    Application.put_env(:refmd, :federation_transport, fn
      :get, "beta.test:8448", ^state_prefix <> cursor_str, _, _ ->
        cursor = String.to_integer(cursor_str)
        page = Map.fetch!(remaining_pages, cursor)
        send(test_pid, {:state_page_fetched, cursor})
        {:ok, %{status: 200, headers: [], body: JSON.encode!(page)}}

      :post, "beta.test:8448", "/_refmd/federation/v1/workspaces/" <> _, _, _ ->
        {:ok,
         %{
           status: 200,
           headers: [],
           body: JSON.encode!(%{"objects" => [], "accounts" => [], "truncated" => false})
         }}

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

    assert :ok = Accounts.upsert_remote_account(member, peer.server)
    assert Sync.authorized_peer?(workspace, peer.server)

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
               "objects" => List.duplicate(%{"type" => 25, "bytes" => Base.encode64(<<1>>)}, 201)
             })

    assert {:error, :forbidden} =
             Replication.receive_transaction("other.test:8448", "t1", %{"workspace" => ws64})

    assert {:ok, %{accepted: 0, pending: 0}} =
             Replication.receive_transaction(peer.server, "t1", %{
               "workspace" => ws64,
               "objects" => []
             })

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

    # Account-records-only transaction BVA: 64 items allowed, 65 items rejected
    member_recs = Accounts.export_account_records_b64(member)
    acct_item = %{"account" => ScenarioFixtures.id64(member), "records" => member_recs}

    assert {:error, :invalid_account_records} =
             Replication.receive_transaction("other.test:8448", "t2", %{
               "account_records" => [acct_item]
             })

    assert {:ok, %{accepted: 0, pending: 0}} =
             Replication.receive_transaction(peer.server, "t3", %{
               "account_records" => List.duplicate(acct_item, 64)
             })

    assert {:error, :invalid_account_records} =
             Replication.receive_transaction(peer.server, "t3b", %{
               "account_records" => List.duplicate(acct_item, 65)
             })

    assert :ok = Replication.backfill_from_peer(workspace, peer.server)

    assert {:error, :backfill_failed} =
             Replication.backfill_from_peer(:crypto.strong_rand_bytes(16), peer.server)

    # backfill_from_peer returns {:error, :backfill_incomplete} when remote never finishes truncation
    Application.put_env(:refmd, :federation_transport, fn
      :post, "beta.test:8448", "/_refmd/federation/v1/workspaces/" <> _, _, _ ->
        {:ok,
         %{
           status: 200,
           headers: [],
           body:
             JSON.encode!(%{
               "objects" => [hd(missing_all)],
               "accounts" => [],
               "truncated" => true
             })
         }}

      _, _, _, _, _ ->
        {:ok, %{status: 500, headers: [], body: ""}}
    end)

    assert {:error, :backfill_incomplete} =
             Replication.backfill_from_peer(workspace, peer.server)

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

    # FederationController HTTP endpoints & strict numeric param validation (400 on negative/non-integer)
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

    for bad_query <- ["?after=-1", "?after=abc"] do
      bad_q_path = state_path <> bad_query

      assert build_conn()
             |> sign_s2s_conn(peer, :get, bad_q_path)
             |> get(bad_q_path)
             |> json_response(400) == %{"error" => "invalid"}
    end

    bad_state_path = "/_refmd/federation/v1/workspaces/not-an-id/state"

    assert build_conn()
           |> sign_s2s_conn(peer, :get, bad_state_path)
           |> get(bad_state_path)
           |> json_response(400)

    missing_path = "/_refmd/federation/v1/workspaces/#{ws64}/missing"
    missing_body = JSON.encode!(%{"known_heads" => [], "limit" => 10})

    assert build_conn()
           |> sign_s2s_conn(peer, :post, missing_path, missing_body)
           |> put_req_header("content-type", "application/json")
           |> post(missing_path, missing_body)
           |> json_response(200)
           |> Map.has_key?("objects")

    for bad_limit <- [-1, "nan"] do
      bad_missing_body = JSON.encode!(%{"known_heads" => [], "limit" => bad_limit})

      assert build_conn()
             |> sign_s2s_conn(peer, :post, missing_path, bad_missing_body)
             |> put_req_header("content-type", "application/json")
             |> post(missing_path, bad_missing_body)
             |> json_response(400) == %{"error" => "invalid"}
    end

    txn_path = "/_refmd/federation/v1/transactions/tx-1"
    txn_body = JSON.encode!(%{"workspace" => ws64, "objects" => []})

    assert build_conn()
           |> sign_s2s_conn(peer, :put, txn_path, txn_body)
           |> put_req_header("content-type", "application/json")
           |> put(txn_path, txn_body)
           |> json_response(200) == %{"accepted" => 0, "pending" => 0}

    acct64 = ScenarioFixtures.id64(member)
    rec_path = "/_refmd/federation/v1/accounts/#{acct64}/records?from=0"

    assert build_conn()
           |> sign_s2s_conn(peer, :get, rec_path)
           |> get(rec_path)
           |> json_response(200)
           |> Map.has_key?("records")

    for bad_rec_q <- ["?from=-1", "?from=abc"] do
      bad_rec_path = "/_refmd/federation/v1/accounts/#{acct64}/records" <> bad_rec_q

      assert build_conn()
             |> sign_s2s_conn(peer, :get, bad_rec_path)
             |> get(bad_rec_path)
             |> json_response(400) == %{"error" => "bad_request"}
    end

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

    # Unauthorized peer receives 403 on workspace state, missing entries, account records, and attachment chunks
    outsider_peer = setup_remote_peer("outsider.test:8448")

    assert build_conn()
           |> sign_s2s_conn(outsider_peer, :get, state_path)
           |> get(state_path)
           |> json_response(403) == %{"error" => "forbidden"}

    assert build_conn()
           |> sign_s2s_conn(outsider_peer, :post, missing_path, missing_body)
           |> put_req_header("content-type", "application/json")
           |> post(missing_path, missing_body)
           |> json_response(403) == %{"error" => "forbidden"}

    # account_records returns 404 (anti-enumeration) when not visible to peer or nonexistent
    assert build_conn()
           |> sign_s2s_conn(outsider_peer, :get, rec_path)
           |> get(rec_path)
           |> json_response(404) == %{"error" => "not_found"}

    assert build_conn()
           |> sign_s2s_conn(outsider_peer, :get, chunk_path)
           |> get(chunk_path)
           |> json_response(403) == %{"error" => "forbidden"}

    unknown_owner_rec_path =
      "/_refmd/federation/v1/accounts/#{ScenarioFixtures.id64(:crypto.strong_rand_bytes(16))}/records?from=0"

    assert build_conn()
           |> sign_s2s_conn(peer, :get, unknown_owner_rec_path)
           |> get(unknown_owner_rec_path)
           |> json_response(404) == %{"error" => "not_found"}
  end
end
