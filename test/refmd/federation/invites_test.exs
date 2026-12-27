defmodule Refmd.Federation.InvitesTest do
  use RefmdWeb.ConnCase, async: false

  alias Refmd.{AccountsFixtures, Protocol, Repo, ScenarioFixtures, V2Fixtures}
  alias Refmd.Federation.{Accounts, Config, HttpClient, Invites, ServerKeyStore, Sync}
  alias Refmd.Federation.Sync.Replication
  alias Refmd.Sync.Scopes

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})
    ScenarioFixtures.reset_scope_servers()

    prev_fed = Application.get_env(:refmd, Refmd.Federation)
    prev_transport = Application.get_env(:refmd, :federation_transport)

    Application.put_env(:refmd, Refmd.Federation,
      enabled: true,
      server_name: "alpha.test",
      allowlist: [],
      denylist: [],
      allow_loopback: true
    )

    ServerKeyStore.clear_cache()
    HttpClient.clear_caches()
    Refmd.Federation.S2sAuth.clear_nonces()

    on_exit(fn ->
      Application.put_env(:refmd, Refmd.Federation, prev_fed || [])

      if prev_transport,
        do: Application.put_env(:refmd, :federation_transport, prev_transport),
        else: Application.delete_env(:refmd, :federation_transport)

      ServerKeyStore.clear_cache()
      HttpClient.clear_caches()
      Refmd.Federation.S2sAuth.clear_nonces()
    end)

    :ok
  end

  defp authed_conn(conn, user) do
    conn
    |> Phoenix.ConnTest.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
    |> put_req_header("sec-fetch-site", "same-origin")
    |> put_req_header("accept", "application/json")
  end

  defp setup_remote_peer(peer_server) do
    {:ok, seed, pk} = Protocol.s2s_generate_signing_key()
    key_id = "ml-dsa-87:peer1"
    valid_until = Refmd.Clock.now_ms() + 7 * 24 * 60 * 60 * 1000
    {:ok, doc} = Protocol.server_key_document_sign(seed, peer_server, key_id, valid_until, [], [])
    {:ok, _} = ServerKeyStore.ingest_remote_document(peer_server, doc)
    %{server: peer_server, key_id: key_id, seed: seed, pk: pk}
  end

  defp sign_s2s_conn(conn, peer, method, path, body) do
    ts = Refmd.Clock.now_ms()
    nonce = :crypto.strong_rand_bytes(16)

    {:ok, sig} =
      Protocol.s2s_sign_request(
        peer.seed,
        peer.key_id,
        peer.server,
        Config.server_name(),
        String.upcase(to_string(method)),
        path,
        ts,
        nonce,
        body
      )

    header =
      ~s(Refmd-S2S origin="#{peer.server}",key_id="#{peer.key_id}",ts="#{ts}",nonce="#{Base.url_encode64(nonce, padding: false)}",sig="#{Base.url_encode64(sig, padding: false)}")

    conn
    |> put_req_header("authorization", header)
    |> put_req_header("content-type", "application/json")
    |> put_req_header("accept", "application/json")
  end

  defp bootstrap_v2_workspace(owner_opts) do
    owner = V2Fixtures.build_account(1, owner_opts)
    [owner_dev] = owner.devices
    {:ok, _} = Scopes.submit(:account, owner.id, owner.initial_submission, owner.id)

    ws = :crypto.strong_rand_bytes(16)
    {create_sub, head_hash, wk_id} = V2Fixtures.build_create_workspace(ws, owner, owner_dev)
    {:ok, _} = Scopes.submit(:workspace, ws, create_sub, owner.id)

    %{ws: ws, owner: owner, owner_dev: owner_dev, head_hash: head_hash, wk_id: wk_id}
  end

  describe "Stage 1 & Stage 2 local federated invite lifecycle" do
    test "creates, stores, lists, broadcasts, and accepts a local-server federated invite via HTTP API" do
      %{ws: ws, owner: owner, owner_dev: owner_dev, head_hash: head_hash} =
        bootstrap_v2_workspace(home_server: "alpha.test")

      invitee = V2Fixtures.build_account(1, home_server: "alpha.test")
      [invitee_dev] = invitee.devices
      {:ok, _} = Scopes.submit(:account, invitee.id, invitee.initial_submission, invitee.id)

      owner_user = AccountsFixtures.bound_user_fixture(owner.id)
      {:ok, owner_user} = Refmd.Accounts.confirm_user(owner_user, false)
      invitee_user = AccountsFixtures.bound_user_fixture(invitee.id)
      {:ok, invitee_user} = Refmd.Accounts.confirm_user(invitee_user, false)

      Phoenix.PubSub.subscribe(Refmd.PubSub, Invites.topic(invitee.id))

      {invite_bytes, _invite_hash} =
        V2Fixtures.build_federated_invite(ws, owner, owner_dev, invitee, [head_hash],
          invitee_home_server: "alpha.test"
        )

      ws64 = ScenarioFixtures.id64(ws)

      # Stage 1: POST /api/federated-invites targeting local server stores invite and broadcasts PubSub
      created =
        build_conn()
        |> authed_conn(owner_user)
        |> post("/api/federated-invites", %{
          "workspace" => ws64,
          "invitee_server" => "alpha.test",
          "invite" => Base.encode64(invite_bytes)
        })
        |> json_response(201)

      assert created["workspace"] == ws64
      assert is_binary(created["invite_hash"])
      assert_receive {:federated_invite_received, ^ws}

      [pending] = Invites.list_pending(invitee.id)
      assert pending.workspace == ws
      assert pending.inviter_server == "alpha.test"

      # Fingerprint mismatch on local target returns 404
      {bad_fp_invite, _} =
        V2Fixtures.build_federated_invite(ws, owner, owner_dev, invitee, [head_hash],
          invitee_home_server: "alpha.test",
          invitee_fingerprint: :crypto.strong_rand_bytes(48)
        )

      assert {:error, :not_found} =
               Invites.send_invite(owner.id, ws, "alpha.test", bad_fp_invite)

      # Unverified invitee (no account scope submitted yet) must NOT bypass a non-nil expected fingerprint
      unsubmitted_invitee = V2Fixtures.build_account(1, home_server: "alpha.test")
      unsubmitted_user = AccountsFixtures.bound_user_fixture(unsubmitted_invitee.id)
      {:ok, _} = Refmd.Accounts.confirm_user(unsubmitted_user, false)

      {unverified_fp_invite, _} =
        V2Fixtures.build_federated_invite(ws, owner, owner_dev, unsubmitted_invitee, [head_hash],
          invitee_home_server: "alpha.test",
          invitee_fingerprint: :crypto.strong_rand_bytes(48)
        )

      assert {:error, :not_found} =
               Invites.send_invite(owner.id, ws, "alpha.test", unverified_fp_invite)

      # Stage 2: POST /api/federated-invites/:id/accept with valid AcceptInvite joins workspace locally
      {accept_entry, _} =
        V2Fixtures.build_accept_invite(ws, [head_hash], invite_bytes, invitee, invitee_dev)

      # Wrong workspace in AcceptInvite is rejected
      other_ws = :crypto.strong_rand_bytes(16)

      {wrong_ws_invite, _} =
        V2Fixtures.build_federated_invite(other_ws, owner, owner_dev, invitee, [head_hash])

      {wrong_ws_accept, _} =
        V2Fixtures.build_accept_invite(
          other_ws,
          [head_hash],
          wrong_ws_invite,
          invitee,
          invitee_dev
        )

      assert {:error, :invalid} = Invites.accept(pending.id, invitee.id, wrong_ws_accept)

      accepted =
        build_conn()
        |> authed_conn(invitee_user)
        |> post("/api/federated-invites/#{pending.id}/accept", %{
          "accept_entry" => Base.encode64(accept_entry)
        })
        |> json_response(200)

      assert accepted == %{"ok" => true, "workspace" => ws64}
      assert Invites.list_pending(invitee.id) == []

      # Invitee is now a member of the workspace DAG
      {:ok, ws_view} = Scopes.view(:workspace, ws)
      members = Protocol.federated_workspace_view_state(ws_view).members
      assert Enum.any?(members, fn {acct, _role, _perms} -> acct == invitee.id end)
    end
  end

  describe "Stage 1 remote delivery & S2S receive_invite" do
    test "delivers remote invite over S2S and maps 200, 404, 429, 500, transport error, and disabled federation" do
      %{ws: ws, owner: owner, owner_dev: owner_dev, head_hash: head_hash} =
        bootstrap_v2_workspace(home_server: "alpha.test")

      invitee = V2Fixtures.build_account(1, home_server: "beta.test:8448")
      owner_user = AccountsFixtures.bound_user_fixture(owner.id)
      {:ok, owner_user} = Refmd.Accounts.confirm_user(owner_user, false)

      {invite_bytes, _} =
        V2Fixtures.build_federated_invite(ws, owner, owner_dev, invitee, [head_hash],
          invitee_home_server: "beta.test:8448"
        )

      ws64 = ScenarioFixtures.id64(ws)

      # 200 OK
      Application.put_env(:refmd, :federation_transport, fn :post, "beta.test:8448", _, _, _ ->
        {:ok, %{status: 201, headers: [], body: ~s({"status":"pending"})}}
      end)

      assert build_conn()
             |> authed_conn(owner_user)
             |> post("/api/federated-invites", %{
               "workspace" => ws64,
               "invitee_server" => "beta.test:8448",
               "invite" => Base.encode64(invite_bytes)
             })
             |> json_response(201)

      # 404 -> :not_found -> HTTP 404
      Application.put_env(:refmd, :federation_transport, fn :post, "beta.test:8448", _, _, _ ->
        {:ok, %{status: 404, headers: [], body: ""}}
      end)

      assert build_conn()
             |> authed_conn(owner_user)
             |> post("/api/federated-invites", %{
               "workspace" => ws64,
               "invitee_server" => "beta.test:8448",
               "invite" => Base.encode64(invite_bytes)
             })
             |> json_response(404)

      # 429 -> :rate_limited -> HTTP 429
      Application.put_env(:refmd, :federation_transport, fn :post, "beta.test:8448", _, _, _ ->
        {:ok, %{status: 429, headers: [], body: ""}}
      end)

      assert build_conn()
             |> authed_conn(owner_user)
             |> post("/api/federated-invites", %{
               "workspace" => ws64,
               "invitee_server" => "beta.test:8448",
               "invite" => Base.encode64(invite_bytes)
             })
             |> json_response(429)

      # 500 -> {:remote_rejected, 500} -> HTTP 502
      Application.put_env(:refmd, :federation_transport, fn :post, "beta.test:8448", _, _, _ ->
        {:ok, %{status: 500, headers: [], body: ""}}
      end)

      assert build_conn()
             |> authed_conn(owner_user)
             |> post("/api/federated-invites", %{
               "workspace" => ws64,
               "invitee_server" => "beta.test:8448",
               "invite" => Base.encode64(invite_bytes)
             })
             |> json_response(502)

      # Transport error -> {:error, :econnrefused}
      Application.put_env(:refmd, :federation_transport, fn :post, "beta.test:8448", _, _, _ ->
        {:error, :econnrefused}
      end)

      assert {:error, :econnrefused} =
               Invites.send_invite(owner.id, ws, "beta.test:8448", invite_bytes)

      # Disabled federation -> :forbidden
      Application.put_env(:refmd, Refmd.Federation, enabled: false, server_name: "alpha.test")

      assert {:error, :forbidden} =
               Invites.send_invite(owner.id, ws, "beta.test:8448", invite_bytes)
    end

    test "receives remote S2S invite via FederationController, enforces origin/fingerprint/pending caps, and accepts remotely" do
      peer = setup_remote_peer("beta.test:8448")
      remote_inviter = V2Fixtures.build_account(1, home_server: "beta.test:8448")
      [inviter_dev] = remote_inviter.devices

      local_invitee = V2Fixtures.build_account(1, home_server: "alpha.test")
      [invitee_dev] = local_invitee.devices

      {:ok, _} =
        Scopes.submit(
          :account,
          local_invitee.id,
          local_invitee.initial_submission,
          local_invitee.id
        )

      invitee_user = AccountsFixtures.bound_user_fixture(local_invitee.id)
      {:ok, invitee_user} = Refmd.Accounts.confirm_user(invitee_user, false)

      ws = :crypto.strong_rand_bytes(16)

      {create_sub, head_hash, _wk_id} =
        V2Fixtures.build_create_workspace(ws, remote_inviter, inviter_dev)

      ws64 = ScenarioFixtures.id64(ws)

      {invite_bytes, _} =
        V2Fixtures.build_federated_invite(
          ws,
          remote_inviter,
          inviter_dev,
          local_invitee,
          [head_hash],
          invitee_home_server: "alpha.test"
        )

      inv_path = "/_refmd/federation/v1/invites/#{ws64}"

      payload =
        JSON.encode!(%{
          "invite" => Base.encode64(invite_bytes),
          "inviter_account" => ScenarioFixtures.id64(remote_inviter.id),
          "inviter_records" => remote_inviter.records_b64
        })

      # 1. Origin server mismatch against verified HomeServerRecord is rejected (400)
      wrong_peer = setup_remote_peer("evil.test:8448")

      assert build_conn()
             |> sign_s2s_conn(wrong_peer, :post, inv_path, payload)
             |> post(inv_path, payload)
             |> json_response(400)

      # 2. Valid S2S invite from matching origin succeeds (200) and caches remote_account
      assert %{"ok" => true, "invite_hash" => _} =
               build_conn()
               |> sign_s2s_conn(peer, :post, inv_path, payload)
               |> post(inv_path, payload)
               |> json_response(200)

      assert Accounts.remote_home_server(remote_inviter.id) == "beta.test:8448"
      [pending] = Invites.list_pending(local_invitee.id)

      # 3. Empty inviter_records falls back to already-stored account scope
      {invite2_bytes, _} =
        V2Fixtures.build_federated_invite(
          ws,
          remote_inviter,
          inviter_dev,
          local_invitee,
          [head_hash],
          invitee_home_server: "alpha.test"
        )

      assert {:ok, _} =
               Invites.receive_invite("beta.test:8448", ws, %{
                 "invite" => Base.encode64(invite2_bytes),
                 "inviter_account" => ScenarioFixtures.id64(remote_inviter.id),
                 "inviter_records" => []
               })

      # 4. Per-origin pending cap (10) returns :rate_limited -> HTTP 429
      now = DateTime.utc_now()

      extra_rows =
        for _ <- 1..9 do
          %{
            id: Ecto.UUID.bingenerate(),
            invite_hash: :crypto.strong_rand_bytes(48),
            workspace: ws,
            invitee_account: local_invitee.id,
            inviter_account: remote_inviter.id,
            inviter_server: "beta.test:8448",
            role: :binary.copy(<<0>>, 16),
            raw_invite: <<1>>,
            expires_at: DateTime.add(now, 3600, :second),
            status: "pending",
            inserted_at: now,
            updated_at: now
          }
        end

      Repo.insert_all("federated_invites", extra_rows)

      assert build_conn()
             |> sign_s2s_conn(peer, :post, inv_path, payload)
             |> post(inv_path, payload)
             |> json_response(429)

      # 5. Stage 2 remote accept: non-200 returns {:join_rejected, status} -> 502, 200 imports join state!
      {accept_entry, _} =
        V2Fixtures.build_accept_invite(ws, [head_hash], invite_bytes, local_invitee, invitee_dev)

      Application.put_env(:refmd, :federation_transport, fn :post, "beta.test:8448", _, _, _ ->
        {:ok, %{status: 403, headers: [], body: ~s({"error":"forbidden"})}}
      end)

      assert build_conn()
             |> authed_conn(invitee_user)
             |> post("/api/federated-invites/#{pending.id}/accept", %{
               "accept_entry" => Base.encode64(accept_entry)
             })
             |> json_response(502)

      # Build a realistic join-state response containing the workspace creation entry + accept entry
      {:ok, [{create_type, create_bytes}]} = Refmd.Sync.Codec.decode_submission(create_sub)

      join_response =
        JSON.encode!(%{
          "accounts" => [
            %{
              "account" => ScenarioFixtures.id64(remote_inviter.id),
              "home_server" => "beta.test:8448",
              "records" => remote_inviter.records_b64
            }
          ],
          "objects" => [
            %{"type" => create_type, "bytes" => Base.encode64(create_bytes)},
            %{"type" => 32, "bytes" => Base.encode64(accept_entry)}
          ],
          "peers" => ["beta.test:8448", "gamma.test:8448"],
          "truncated" => false
        })

      Application.put_env(:refmd, :federation_transport, fn :post, "beta.test:8448", _, _, _ ->
        {:ok, %{status: 200, headers: [], body: join_response}}
      end)

      assert build_conn()
             |> authed_conn(invitee_user)
             |> post("/api/federated-invites/#{pending.id}/accept", %{
               "accept_entry" => Base.encode64(accept_entry)
             })
             |> json_response(200) == %{"ok" => true, "workspace" => ws64}

      assert "beta.test:8448" in Sync.list_peers(ws)
      assert "gamma.test:8448" in Sync.list_peers(ws)

      {:ok, ws_view} = Scopes.view(:workspace, ws)
      assert ws_view != nil

      member_ids =
        ws_view
        |> Protocol.federated_workspace_view_state()
        |> Map.fetch!(:members)
        |> Enum.map(&elem(&1, 0))

      assert remote_inviter.id in member_ids
      assert local_invitee.id in member_ids
    end

    test "FederationController handle_join accepts remote AcceptInvite, exports state, and rejects replay/mismatched origin" do
      %{ws: ws, owner: owner, owner_dev: owner_dev, head_hash: head_hash} =
        bootstrap_v2_workspace(home_server: "alpha.test")

      _owner_user = AccountsFixtures.bound_user_fixture(owner.id)
      peer = setup_remote_peer("beta.test:8448")
      remote_invitee = V2Fixtures.build_account(1, home_server: "beta.test:8448")
      [invitee_dev] = remote_invitee.devices

      {invite_bytes, _} =
        V2Fixtures.build_federated_invite(ws, owner, owner_dev, remote_invitee, [head_hash],
          invitee_home_server: "beta.test:8448"
        )

      {accept_entry, _} =
        V2Fixtures.build_accept_invite(ws, [head_hash], invite_bytes, remote_invitee, invitee_dev)

      ws64 = ScenarioFixtures.id64(ws)
      join_path = "/_refmd/federation/v1/workspaces/#{ws64}/join"

      join_payload =
        JSON.encode!(%{
          "accept_entry" => Base.encode64(accept_entry),
          "account" => ScenarioFixtures.id64(remote_invitee.id),
          "account_records" => remote_invitee.records_b64
        })

      # Origin server mismatch against invitee_home_server -> 403
      wrong_peer = setup_remote_peer("wrong.test:8448")

      assert build_conn()
             |> sign_s2s_conn(wrong_peer, :post, join_path, join_payload)
             |> post(join_path, join_payload)
             |> json_response(403)

      # Valid join from beta.test:8448 succeeds (200) and returns exported workspace state
      resp =
        build_conn()
        |> sign_s2s_conn(peer, :post, join_path, join_payload)
        |> post(join_path, join_payload)
        |> json_response(200)

      assert resp["workspace"] == ws64
      assert resp["is_v2"] == true
      assert "beta.test:8448" in resp["peers"]
      assert length(resp["objects"]) >= 2

      # Replaying the exact same AcceptInvite entry_hash is rejected (403)
      assert {:error, :forbidden} =
               Replication.handle_join("beta.test:8448", ws, %{
                 "accept_entry" => Base.encode64(accept_entry),
                 "account" => ScenarioFixtures.id64(remote_invitee.id),
                 "account_records" => remote_invitee.records_b64
               })

      # export_missing with up-to-date heads returns empty objects
      {:ok, ws_view} = Scopes.view(:workspace, ws)
      current_heads = Protocol.federated_workspace_view_state(ws_view).heads

      assert {:ok, %{"objects" => [], "accounts" => []}} =
               Replication.export_missing(ws, current_heads, 10)

      # receive_transaction with a valid v2 object and a pending v2 object exercises
      # batch accept, per-object pending fallback, and backfill cooldown
      remote_invitee2 = V2Fixtures.build_account(1, home_server: "beta.test:8448")
      [invitee2_dev] = remote_invitee2.devices

      {invite2, _} =
        V2Fixtures.build_federated_invite(ws, owner, owner_dev, remote_invitee2, current_heads,
          invitee_home_server: "beta.test:8448"
        )

      {accept2, _} =
        V2Fixtures.build_accept_invite(
          ws,
          current_heads,
          invite2,
          remote_invitee2,
          invitee2_dev
        )

      assert {:ok, %{accepted: 1, pending: 0}} =
               Replication.receive_transaction("beta.test:8448", "tx-valid-1", %{
                 "workspace" => ws64,
                 "account_records" => [
                   %{
                     "account" => ScenarioFixtures.id64(remote_invitee2.id),
                     "records" => remote_invitee2.records_b64
                   }
                 ],
                 "objects" => [%{"type" => 32, "bytes" => Base.encode64(accept2)}]
               })

      # Out-of-order DAG convergence: child AuthorizationEntryV2 arrives before parent
      # -> returns {:error, :retry_later} (HTTP 409), triggers /missing backfill that
      # actually supplies the missing parent entry, and retrying child converges both members!
      {:ok, ws_view2} = Scopes.view(:workspace, ws)
      heads_before = Protocol.federated_workspace_view_state(ws_view2).heads

      remote_invitee3 = V2Fixtures.build_account(1, home_server: "beta.test:8448")
      [invitee3_dev] = remote_invitee3.devices

      {invite3, _} =
        V2Fixtures.build_federated_invite(ws, owner, owner_dev, remote_invitee3, heads_before,
          invitee_home_server: "beta.test:8448"
        )

      {accept_parent, parent_hash} =
        V2Fixtures.build_accept_invite(
          ws,
          heads_before,
          invite3,
          remote_invitee3,
          invitee3_dev
        )

      remote_invitee4 = V2Fixtures.build_account(1, home_server: "beta.test:8448")
      [invitee4_dev] = remote_invitee4.devices

      {invite4, _} =
        V2Fixtures.build_federated_invite(ws, owner, owner_dev, remote_invitee4, [parent_hash],
          invitee_home_server: "beta.test:8448"
        )

      {accept_child, _child_hash} =
        V2Fixtures.build_accept_invite(
          ws,
          [parent_hash],
          invite4,
          remote_invitee4,
          invitee4_dev
        )

      test_pid = self()

      backfill_body =
        JSON.encode!(%{
          "objects" => [
            %{"type" => 32, "bytes" => Base.encode64(accept_parent)}
          ],
          "accounts" => [
            %{
              "account" => ScenarioFixtures.id64(remote_invitee3.id),
              "records" => remote_invitee3.records_b64
            }
          ]
        })

      Application.put_env(:refmd, :federation_transport, fn
        :post, "beta.test:8448", "/_refmd/federation/v1/workspaces/" <> _, _, _ ->
          send(test_pid, :backfill_served)
          {:ok, %{status: 200, headers: [], body: backfill_body}}
      end)

      child_txn_payload = %{
        "workspace" => ws64,
        "account_records" => [
          %{
            "account" => ScenarioFixtures.id64(remote_invitee4.id),
            "records" => remote_invitee4.records_b64
          }
        ],
        "objects" => [%{"type" => 32, "bytes" => Base.encode64(accept_child)}]
      }

      child_txn_path = "/_refmd/federation/v1/transactions/tx-pend-1"
      child_txn_body = JSON.encode!(child_txn_payload)

      assert build_conn()
             |> sign_s2s_conn(peer, :put, child_txn_path, child_txn_body)
             |> put(child_txn_path, child_txn_body)
             |> json_response(409) == %{"error" => "retry_later"}

      assert_receive :backfill_served, 2_000

      # Wait briefly for async backfill task to commit accept_parent into Scopes
      Enum.reduce_while(1..50, nil, fn _, _ ->
        {:ok, v} = Scopes.view(:workspace, ws)

        ids =
          v
          |> Protocol.federated_workspace_view_state()
          |> Map.fetch!(:members)
          |> Enum.map(&elem(&1, 0))

        if remote_invitee3.id in ids do
          {:halt, :ok}
        else
          Process.sleep(20)
          {:cont, nil}
        end
      end)

      # Retrying the child transaction now succeeds (200, accepted: 1, pending: 0)
      assert {:ok, %{accepted: 1, pending: 0}} =
               Replication.receive_transaction("beta.test:8448", "tx-pend-2", child_txn_payload)

      # Re-delivering the exact same transaction is idempotent (duplicate -> accepted: 1)
      assert {:ok, %{accepted: 1, pending: 0}} =
               Replication.receive_transaction("beta.test:8448", "tx-pend-3", child_txn_payload)

      {:ok, converged_view} = Scopes.view(:workspace, ws)

      converged_members =
        converged_view
        |> Protocol.federated_workspace_view_state()
        |> Map.fetch!(:members)
        |> Enum.map(&elem(&1, 0))

      assert remote_invitee3.id in converged_members
      assert remote_invitee4.id in converged_members
    end

    test "backfill_from_peer paginates across multiple /missing batches until heads stop advancing" do
      %{ws: ws, owner: owner, owner_dev: owner_dev, head_hash: head_hash} =
        bootstrap_v2_workspace(home_server: "alpha.test")

      _owner_user = AccountsFixtures.bound_user_fixture(owner.id)
      _peer = setup_remote_peer("beta.test:8448")
      Sync.register_peer(ws, "beta.test:8448")

      member_a = V2Fixtures.build_account(1, home_server: "beta.test:8448")
      [dev_a] = member_a.devices

      {inv_a, _} =
        V2Fixtures.build_federated_invite(ws, owner, owner_dev, member_a, [head_hash],
          invitee_home_server: "beta.test:8448"
        )

      {accept_a, hash_a} =
        V2Fixtures.build_accept_invite(ws, [head_hash], inv_a, member_a, dev_a)

      member_b = V2Fixtures.build_account(1, home_server: "beta.test:8448")
      [dev_b] = member_b.devices

      {inv_b, _} =
        V2Fixtures.build_federated_invite(ws, owner, owner_dev, member_b, [hash_a],
          invitee_home_server: "beta.test:8448"
        )

      {accept_b, _hash_b} =
        V2Fixtures.build_accept_invite(ws, [hash_a], inv_b, member_b, dev_b)

      page_counter = :counters.new(1, [:atomics])

      Application.put_env(:refmd, :federation_transport, fn
        :post, "beta.test:8448", "/_refmd/federation/v1/workspaces/" <> _, _, _ ->
          :counters.add(page_counter, 1, 1)

          body =
            case :counters.get(page_counter, 1) do
              1 ->
                JSON.encode!(%{
                  "objects" => [%{"type" => 32, "bytes" => Base.encode64(accept_a)}],
                  "accounts" => [
                    %{
                      "account" => ScenarioFixtures.id64(member_a.id),
                      "records" => member_a.records_b64
                    }
                  ]
                })

              2 ->
                JSON.encode!(%{
                  "objects" => [%{"type" => 32, "bytes" => Base.encode64(accept_b)}],
                  "accounts" => [
                    %{
                      "account" => ScenarioFixtures.id64(member_b.id),
                      "records" => member_b.records_b64
                    }
                  ]
                })

              _ ->
                JSON.encode!(%{"objects" => [], "accounts" => []})
            end

          {:ok, %{status: 200, headers: [], body: body}}
      end)

      assert :ok = Replication.backfill_from_peer(ws, "beta.test:8448")
      assert :counters.get(page_counter, 1) == 3

      {:ok, view} = Scopes.view(:workspace, ws)

      members =
        view
        |> Protocol.federated_workspace_view_state()
        |> Map.fetch!(:members)
        |> Enum.map(&elem(&1, 0))

      assert member_a.id in members
      assert member_b.id in members
    end
  end

  describe "rejections and error paths" do
    test "rejects invalid invites, unauthorized send_invite, non-owner create, and missing accept" do
      scenario = ScenarioFixtures.sync_scenario()
      owner = Base.decode64!(scenario["owner"])
      member = Base.decode64!(scenario["member"])
      workspace = Base.decode64!(scenario["workspace"])
      ws64 = ScenarioFixtures.id64(workspace)

      for idx <- [0, 1, 2, 3] do
        {:ok, _} = ScenarioFixtures.submit_step(Enum.at(scenario["steps"], idx), owner)
      end

      member_user = AccountsFixtures.bound_user_fixture(member)
      {:ok, member_user} = Refmd.Accounts.confirm_user(member_user, false)

      assert build_conn()
             |> authed_conn(member_user)
             |> post("/api/federated-invites", %{
               "workspace" => ws64,
               "invitee_server" => "beta.test:8448",
               "invite" => Base.encode64(<<1>>)
             })
             |> json_response(403)

      assert build_conn()
             |> authed_conn(member_user)
             |> post("/api/federated-invites/#{Ecto.UUID.generate()}/accept", %{
               "accept_entry" => Base.encode64(<<1>>)
             })
             |> json_response(404)

      member_recs = Accounts.export_account_records_b64(member)

      assert {:error, :invalid} =
               Invites.receive_invite("beta.test:8448", workspace, %{
                 "invite" => Base.encode64(<<1, 2, 3>>),
                 "inviter_account" => ScenarioFixtures.id64(member),
                 "inviter_records" => member_recs
               })

      assert {:error, :forbidden} =
               Invites.send_invite(
                 owner,
                 :crypto.strong_rand_bytes(16),
                 "beta.test:8448",
                 <<1, 2, 3>>
               )
    end
  end

  describe "Stage 2 join race resilience (issue #69)" do
    test "does not drop early or mid-join workspace_key_delivery_v2 transactions and retries them cleanly" do
      import Ecto.Query
      alias Refmd.Federation.Outbox
      alias Refmd.Sync.ObjectType
      require ObjectType

      peer = setup_remote_peer("beta.test:8448")

      remote_inviter =
        V2Fixtures.build_account(1, home_server: "beta.test:8448", encryption_key: true)

      [inviter_dev] = remote_inviter.devices

      local_invitee =
        V2Fixtures.build_account(1, home_server: "alpha.test", encryption_key: true)

      [invitee_dev] = local_invitee.devices

      {:ok, _} =
        Scopes.submit(
          :account,
          local_invitee.id,
          local_invitee.initial_submission,
          local_invitee.id
        )

      invitee_user = AccountsFixtures.bound_user_fixture(local_invitee.id)
      {:ok, invitee_user} = Refmd.Accounts.confirm_user(invitee_user, false)

      ws = :crypto.strong_rand_bytes(16)
      ws64 = ScenarioFixtures.id64(ws)

      {create_sub, create_hash, wk_id} =
        V2Fixtures.build_create_workspace(ws, remote_inviter, inviter_dev)

      {:ok, [{create_type, create_bytes}]} = Refmd.Sync.Codec.decode_submission(create_sub)

      {invite_bytes, _} =
        V2Fixtures.build_federated_invite(
          ws,
          remote_inviter,
          inviter_dev,
          local_invitee,
          [create_hash],
          invitee_home_server: "alpha.test"
        )

      # Stage 1: remote invite arrives and sits as `pending` in federated_invites
      inv_path = "/_refmd/federation/v1/invites/#{ws64}"

      inv_payload =
        JSON.encode!(%{
          "invite" => Base.encode64(invite_bytes),
          "inviter_account" => ScenarioFixtures.id64(remote_inviter.id),
          "inviter_records" => remote_inviter.records_b64
        })

      assert build_conn()
             |> sign_s2s_conn(peer, :post, inv_path, inv_payload)
             |> post(inv_path, inv_payload)
             |> json_response(200)

      [pending] = Invites.list_pending(local_invitee.id)

      {accept_entry, accept_hash} =
        V2Fixtures.build_accept_invite(
          ws,
          [create_hash],
          invite_bytes,
          local_invitee,
          invitee_dev
        )

      # Inviter's client wraps workspace_key_delivery_v2 anchored to `accept_hash`
      wk_delivery =
        V2Fixtures.build_workspace_key_delivery_v2(
          ws,
          wk_id,
          local_invitee.id,
          remote_inviter,
          inviter_dev,
          [accept_hash]
        )

      txn_path = "/_refmd/federation/v1/transactions/txn-early-wk"

      txn_body =
        JSON.encode!(%{
          "workspace" => ws64,
          "objects" => [
            %{
              "type" => ObjectType.workspace_key_delivery_v2(),
              "bytes" => Base.encode64(wk_delivery)
            }
          ],
          "account_records" => []
        })

      # Race Window 1 (pre-import): S2S transaction arrives BEFORE import_join_state creates workspace scope.
      # Must return 409 (retryable in Outbox), NOT 403 (which Outbox permanently deletes!), while
      # an unrelated workspace with no pending invite still gets 403.
      outsider = setup_remote_peer("outsider.test:8448")
      unrelated_ws64 = ScenarioFixtures.id64(:crypto.strong_rand_bytes(16))

      unrelated_txn_body =
        JSON.encode!(%{
          "workspace" => unrelated_ws64,
          "objects" => [],
          "account_records" => []
        })

      assert build_conn()
             |> sign_s2s_conn(outsider, :put, txn_path, unrelated_txn_body)
             |> put(txn_path, unrelated_txn_body)
             |> json_response(403) == %{"error" => "forbidden"}

      assert build_conn()
             |> sign_s2s_conn(peer, :put, txn_path, txn_body)
             |> put(txn_path, txn_body)
             |> json_response(409) == %{"error" => "retry_later"}

      # Verify Outbox retains the row and increments attempts on 409 instead of deleting it!
      Outbox.enqueue_txn("alpha.test", 10, ws, txn_body)
      [outbox_id] = Repo.all(from(o in "federation_outbox", select: o.id))

      Application.put_env(:refmd, :federation_transport, fn :put, "alpha.test", _, _, _ ->
        {:ok, %{status: 409, headers: [], body: ~s({"error":"retry_later"})}}
      end)

      assert {:error, _} = Outbox.deliver_by_id(outbox_id)

      assert Repo.one(
               from(o in "federation_outbox", where: o.id == ^outbox_id, select: o.attempts)
             ) ==
               1

      Repo.delete_all("federation_outbox")

      # Race Window 2 (mid-import / out-of-order): workspace has CreateWorkspace committed,
      # peer is authorized, but AcceptInvite has not been applied yet!
      # Must return 409 (retry_later), NOT 200 OK (which caused Outbox to delete the key delivery!).
      {:ok, _} =
        Scopes.submit_federated(
          :workspace,
          ws,
          Refmd.Sync.Codec.encode_submission([{create_type, create_bytes}]),
          nil,
          peer.server,
          importing: true
        )

      # importing: true must NOT prematurely register peers or enqueue echo outbox rows
      assert Sync.list_peers(ws) == []
      assert Repo.all(from(o in "federation_outbox", select: o.id)) == []

      txn_path2 = "/_refmd/federation/v1/transactions/txn-mid-wk"

      Application.put_env(:refmd, :federation_transport, fn
        :post, "beta.test:8448", "/_refmd/federation/v1/workspaces/" <> _, _, _ ->
          {:ok, %{status: 200, headers: [], body: ~s({"objects":[],"accounts":[]})}}
      end)

      assert build_conn()
             |> sign_s2s_conn(peer, :put, txn_path2, txn_body)
             |> put(txn_path2, txn_body)
             |> json_response(409) == %{"error" => "retry_later"}

      # Also exercise mixed chunk fallback (already-stored object + mid-join forbidden/pending key delivery)
      # and import_join_state per-object error fallback when a corrupted object is appended.
      owner_wk_delivery =
        V2Fixtures.build_workspace_key_delivery_v2(
          ws,
          wk_id,
          remote_inviter.id,
          remote_inviter,
          inviter_dev,
          [create_hash]
        )

      mixed_txn_body =
        JSON.encode!(%{
          "workspace" => ws64,
          "objects" => [
            %{
              "type" => ObjectType.workspace_key_delivery_v2(),
              "bytes" => Base.encode64(owner_wk_delivery)
            },
            %{
              "type" => ObjectType.workspace_key_delivery_v2(),
              "bytes" => Base.encode64(wk_delivery)
            }
          ],
          "account_records" => []
        })

      assert {:error, :retry_later} =
               Replication.receive_transaction(
                 peer.server,
                 "txn-mixed-wk",
                 JSON.decode!(mixed_txn_body)
               )

      assert {:error, _} =
               Replication.import_join_state(ws, peer.server, %{
                 "accounts" => [],
                 "objects" => [
                   %{"type" => create_type, "bytes" => Base.encode64(create_bytes)},
                   %{"type" => 25, "bytes" => Base.encode64(<<1, 2, 3>>)}
                 ],
                 "peers" => [peer.server]
               })

      # Now Stage 2 accept completes `import_join_state` (including duplicate CreateWorkspace + new AcceptInvite)
      join_response =
        JSON.encode!(%{
          "accounts" => [
            %{
              "account" => ScenarioFixtures.id64(remote_inviter.id),
              "home_server" => "beta.test:8448",
              "records" => remote_inviter.records_b64
            }
          ],
          "objects" => [
            %{"type" => create_type, "bytes" => Base.encode64(create_bytes)},
            %{
              "type" => ObjectType.authorization_entry_v2(),
              "bytes" => Base.encode64(accept_entry)
            }
          ],
          "peers" => ["beta.test:8448"],
          "truncated" => false
        })

      Application.put_env(:refmd, :federation_transport, fn :post, "beta.test:8448", _, _, _ ->
        {:ok, %{status: 200, headers: [], body: join_response}}
      end)

      assert build_conn()
             |> authed_conn(invitee_user)
             |> post("/api/federated-invites/#{pending.id}/accept", %{
               "accept_entry" => Base.encode64(accept_entry)
             })
             |> json_response(200) == %{"ok" => true, "workspace" => ws64}

      # Retried S2S transaction for workspace_key_delivery_v2 now succeeds (200, accepted: 1)!
      txn_path3 = "/_refmd/federation/v1/transactions/txn-retry-wk"

      assert build_conn()
             |> sign_s2s_conn(peer, :put, txn_path3, txn_body)
             |> put(txn_path3, txn_body)
             |> json_response(200) == %{"accepted" => 1, "pending" => 0}

      key_count =
        Repo.one(
          from(o in "objects",
            where:
              o.scope_kind == "workspace" and o.scope_id == ^ws and
                o.object_type == ^ObjectType.workspace_key_delivery_v2() and
                o.recipient_account == ^local_invitee.id,
            select: count()
          )
        )

      assert key_count == 1
    end

    test "3-server Stage-2 join race: third-party peer pushing WorkspaceKeyDeliveryV2 during pending invite gets 409 (not 403) and converges on retry" do
      import Ecto.Query
      alias Refmd.Sync.ObjectType
      require ObjectType

      inviter_peer = setup_remote_peer("beta.test:8448")
      third_peer = setup_remote_peer("gamma.test:8448")
      outsider = setup_remote_peer("outsider.test:8448")

      remote_inviter =
        V2Fixtures.build_account(1, home_server: "beta.test:8448", encryption_key: true)

      [inviter_dev] = remote_inviter.devices

      gamma_member =
        V2Fixtures.build_account(1, home_server: "gamma.test:8448", encryption_key: true)

      [gamma_dev] = gamma_member.devices

      local_invitee =
        V2Fixtures.build_account(1, home_server: "alpha.test", encryption_key: true)

      [invitee_dev] = local_invitee.devices

      {:ok, _} =
        Scopes.submit(
          :account,
          local_invitee.id,
          local_invitee.initial_submission,
          local_invitee.id
        )

      invitee_user = AccountsFixtures.bound_user_fixture(local_invitee.id)
      {:ok, invitee_user} = Refmd.Accounts.confirm_user(invitee_user, false)

      ws = :crypto.strong_rand_bytes(16)
      ws64 = ScenarioFixtures.id64(ws)

      # Workspace created by remote_inviter (beta) and already has gamma_member (gamma) as a peer
      {create_sub, create_hash, wk_id} =
        V2Fixtures.build_create_workspace(ws, remote_inviter, inviter_dev)

      {:ok, [{create_type, create_bytes}]} = Refmd.Sync.Codec.decode_submission(create_sub)

      {gamma_invite, _} =
        V2Fixtures.build_federated_invite(
          ws,
          remote_inviter,
          inviter_dev,
          gamma_member,
          [create_hash],
          invitee_home_server: "gamma.test:8448"
        )

      {gamma_accept, gamma_accept_hash} =
        V2Fixtures.build_accept_invite(
          ws,
          [create_hash],
          gamma_invite,
          gamma_member,
          gamma_dev
        )

      # Server B (beta.test:8448) invites local_invitee (alpha.test)
      {invite_bytes, _} =
        V2Fixtures.build_federated_invite(
          ws,
          remote_inviter,
          inviter_dev,
          local_invitee,
          [gamma_accept_hash],
          invitee_home_server: "alpha.test"
        )

      inv_path = "/_refmd/federation/v1/invites/#{ws64}"

      inv_payload =
        JSON.encode!(%{
          "invite" => Base.encode64(invite_bytes),
          "inviter_account" => ScenarioFixtures.id64(remote_inviter.id),
          "inviter_records" => remote_inviter.records_b64
        })

      assert build_conn()
             |> sign_s2s_conn(inviter_peer, :post, inv_path, inv_payload)
             |> post(inv_path, inv_payload)
             |> json_response(200)

      [pending] = Invites.list_pending(local_invitee.id)

      {accept_entry, accept_hash} =
        V2Fixtures.build_accept_invite(
          ws,
          [gamma_accept_hash],
          invite_bytes,
          local_invitee,
          invitee_dev
        )

      # Server C (gamma.test:8448 — NOT the inviter beta.test:8448!) learns about accept_entry
      # and immediately pushes WorkspaceKeyDeliveryV2 to alpha.test BEFORE alpha.test finishes import_join_state!
      gamma_wk_delivery =
        V2Fixtures.build_workspace_key_delivery_v2(
          ws,
          wk_id,
          local_invitee.id,
          gamma_member,
          gamma_dev,
          [accept_hash]
        )

      txn_path = "/_refmd/federation/v1/transactions/txn-3server-early"

      txn_body =
        JSON.encode!(%{
          "workspace" => ws64,
          "objects" => [
            %{
              "type" => ObjectType.workspace_key_delivery_v2(),
              "bytes" => Base.encode64(gamma_wk_delivery)
            }
          ],
          "account_records" => []
        })

      # Must return 409 retry_later (NOT 403 forbidden!) so gamma's Outbox retries instead of deleting!
      assert build_conn()
             |> sign_s2s_conn(third_peer, :put, txn_path, txn_body)
             |> put(txn_path, txn_body)
             |> json_response(409) == %{"error" => "retry_later"}

      # Stage-2 accept completes with beta.test:8448
      join_response =
        JSON.encode!(%{
          "accounts" => [
            %{
              "account" => ScenarioFixtures.id64(remote_inviter.id),
              "home_server" => "beta.test:8448",
              "records" => remote_inviter.records_b64
            },
            %{
              "account" => ScenarioFixtures.id64(gamma_member.id),
              "home_server" => "gamma.test:8448",
              "records" => gamma_member.records_b64
            }
          ],
          "objects" => [
            %{"type" => create_type, "bytes" => Base.encode64(create_bytes)},
            %{
              "type" => ObjectType.authorization_entry_v2(),
              "bytes" => Base.encode64(gamma_accept)
            },
            %{
              "type" => ObjectType.authorization_entry_v2(),
              "bytes" => Base.encode64(accept_entry)
            }
          ],
          "peers" => ["beta.test:8448", "gamma.test:8448"],
          "truncated" => false
        })

      Application.put_env(:refmd, :federation_transport, fn :post, "beta.test:8448", _, _, _ ->
        {:ok, %{status: 200, headers: [], body: join_response}}
      end)

      assert build_conn()
             |> authed_conn(invitee_user)
             |> post("/api/federated-invites/#{pending.id}/accept", %{
               "accept_entry" => Base.encode64(accept_entry)
             })
             |> json_response(200) == %{"ok" => true, "workspace" => ws64}

      # Server C (gamma.test:8448) retries -> 200 OK, accepted: 1, key delivery persisted!
      txn_path2 = "/_refmd/federation/v1/transactions/txn-3server-retry"

      assert build_conn()
             |> sign_s2s_conn(third_peer, :put, txn_path2, txn_body)
             |> put(txn_path2, txn_body)
             |> json_response(200) == %{"accepted" => 1, "pending" => 0}

      key_count =
        Repo.one(
          from(o in "objects",
            where:
              o.scope_kind == "workspace" and o.scope_id == ^ws and
                o.object_type == ^ObjectType.workspace_key_delivery_v2() and
                o.recipient_account == ^local_invitee.id,
            select: count()
          )
        )

      assert key_count == 1

      # Now that the invite is accepted, an actual non-peer outsider gets 403 Forbidden!
      txn_path3 = "/_refmd/federation/v1/transactions/txn-outsider-post-join"

      assert build_conn()
             |> sign_s2s_conn(outsider, :put, txn_path3, txn_body)
             |> put(txn_path3, txn_body)
             |> json_response(403) == %{"error" => "forbidden"}
    end

    test "enforces @max_pending_invites_per_origin = 10 across 9, 10, and 11 pending invites" do
      inviter = V2Fixtures.build_account(1, home_server: "beta.test:8448")
      [inviter_dev] = inviter.devices
      invitee = V2Fixtures.build_account(1, home_server: "alpha.test")

      assert {:ok, _} =
               Scopes.submit(:account, invitee.id, invitee.initial_submission, invitee.id)

      invitee_user = AccountsFixtures.bound_user_fixture(invitee.id)
      {:ok, _} = Refmd.Accounts.confirm_user(invitee_user, false)

      make_payload = fn ->
        ws = :crypto.strong_rand_bytes(16)
        {_sub, head_hash, _wk} = V2Fixtures.build_create_workspace(ws, inviter, inviter_dev)

        {invite_bytes, _} =
          V2Fixtures.build_federated_invite(ws, inviter, inviter_dev, invitee, [head_hash],
            invitee_home_server: "alpha.test"
          )

        {ws,
         %{
           "invite" => Base.encode64(invite_bytes),
           "inviter_account" => ScenarioFixtures.id64(inviter.id),
           "inviter_records" => Enum.map(inviter.records, &Base.encode64/1)
         }}
      end

      # Invites 1..9 and 10 (exact @max_pending_invites_per_origin = 10) succeed
      for _ <- 1..10 do
        {ws, payload} = make_payload.()
        assert {:ok, _} = Invites.receive_invite("beta.test:8448", ws, payload)
      end

      assert length(Invites.list_pending(invitee.id)) == 10

      # 11th pending invite from the same origin to the same invitee is rate-limited
      {ws11, payload11} = make_payload.()

      assert {:error, :rate_limited} =
               Invites.receive_invite("beta.test:8448", ws11, payload11)
    end
  end
end
