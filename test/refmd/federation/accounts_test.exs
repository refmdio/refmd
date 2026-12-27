defmodule Refmd.Federation.AccountsTest do
  use RefmdWeb.ConnCase, async: false

  import Ecto.Query

  alias Refmd.{AccountsFixtures, Protocol, Repo, ScenarioFixtures}
  alias Refmd.Federation.{Accounts, Config, HttpClient, Invites, Outbox, ServerKeyStore, Sync}

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})
    ScenarioFixtures.reset_scope_servers()

    prev_fed = Application.get_env(:refmd, Refmd.Federation)
    prev_transport = Application.get_env(:refmd, :federation_transport)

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

      ServerKeyStore.clear_cache()
      HttpClient.clear_caches()
      Refmd.Federation.S2sAuth.clear_nonces()
    end)

    %{scenario: ScenarioFixtures.sync_scenario()}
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

  test "claims handles, checks availability, resolves local/remote handles, and supports batch account queries",
       %{scenario: scenario} do
    %{owner: owner, member: member, workspace: workspace} =
      bootstrap_scenario(scenario, [0, 1, 2, 3])

    unbound = AccountsFixtures.user_fixture()
    alice = AccountsFixtures.bound_user_fixture(owner) |> confirm_user!()

    assert {:error, :no_account} = Accounts.claim_handle(unbound, "alice")
    assert {:error, :invalid} = Accounts.claim_handle(alice, 123)
    assert {:error, :invalid} = Accounts.claim_handle(alice, "admin")
    assert {:error, :invalid} = Accounts.check_handle_available(alice, 123)
    assert {:error, :invalid} = Accounts.check_handle_available(alice, "admin")

    assert {:ok, %{available: true, handle: "alice", full_handle: "@alice:alpha.test"}} =
             Accounts.check_handle_available(unbound, "@Alice")

    assert {:ok, %{handle: "alice", full_handle: "@alice:alpha.test"}} =
             Accounts.claim_handle(alice, "Alice")

    assert {:ok, %{available: true}} = Accounts.check_handle_available(alice, "alice")
    assert {:ok, %{available: false}} = Accounts.check_handle_available(unbound, "alice")

    other =
      AccountsFixtures.bound_user_fixture(:crypto.strong_rand_bytes(16)) |> confirm_user!()

    assert {:error, :taken} = Accounts.claim_handle(other, "alice")

    assert {:ok, %{id: id}} = Accounts.get_local_user_by_handle("ALICE")
    assert id == alice.id
    assert {:error, :not_found} = Accounts.get_local_user_by_handle("nobody")
    assert {:error, :not_found} = Accounts.get_local_user_by_handle(nil)

    assert Accounts.local_account?(owner)
    refute Accounts.local_account?(member)
    refute Accounts.local_account?("short")

    assert Accounts.records_visible_to_peer?(owner, "beta.test")
    refute Accounts.records_visible_to_peer?(member, "beta.test")
    Sync.register_peer(workspace, "beta.test")
    assert Accounts.records_visible_to_peer?(member, "beta.test")
    refute Accounts.records_visible_to_peer?("bad", "beta.test")

    assert {:ok, %{account: ^owner, handle: "@alice:alpha.test", home_server: "alpha.test"}} =
             Accounts.resolve_handle("@Alice:Alpha.Test")

    assert {:error, :not_found} = Accounts.resolve_handle("@ghost:alpha.test")
    assert {:error, :invalid} = Accounts.resolve_handle("not-a-handle")

    assert {:error, :local_account} = Accounts.upsert_remote_account(owner, "beta.test")
    assert {:error, :local_account} = Accounts.upsert_remote_account(member, "alpha.test")
    assert {:error, :local_account} = Accounts.upsert_remote_account(member, "127.0.0.1")
    assert :ok = Accounts.upsert_remote_account(member, "beta.test", "@bob:beta.test")
    assert Accounts.remote_home_server(member) == "beta.test"
    assert Accounts.remote_home_server(owner) == nil

    # Batch remote_home_servers/1 and export_accounts_records_b64/1
    assert Accounts.remote_home_servers([]) == %{}
    assert Accounts.remote_home_servers([owner, member, "bad"]) == %{member => "beta.test"}
    assert Accounts.export_accounts_records_b64([]) == %{}
    exported_batch = Accounts.export_accounts_records_b64([owner, member])
    assert exported_batch[owner] == Accounts.export_account_records_b64(owner)
    assert exported_batch[member] == Accounts.export_account_records_b64(member)

    assert :ok = Accounts.ingest_account_records(member, [], "beta.test")

    assert {:error, :invalid_record} =
             Accounts.ingest_account_records(member, [<<1, 2, 3>>], "beta.test")

    member_recs_b64 = Accounts.export_account_records_b64(member)
    member_recs = Enum.map(member_recs_b64, &Base.decode64!/1)
    assert :ok = Accounts.ingest_account_records(member, member_recs, "beta.test")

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

    rl_caller = "rl-caller-#{System.unique_integer([:positive])}"
    for _ <- 1..10, do: Accounts.resolve_handle("@missing:beta.test:8448", rl_caller)

    assert {:error, :rate_limited} =
             Accounts.resolve_handle("@missing:beta.test:8448", rl_caller)

    Application.put_env(:refmd, Refmd.Federation, enabled: false, server_name: "alpha.test")
    assert {:error, :forbidden} = Accounts.resolve_handle("@bob:beta.test:8448")
  end

  test "ServerKeyStore fetches remote keys, falls back to DB, enforces cooldown, and rotates keys" do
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

    assert {:ok, ^pk1} = ServerKeyStore.fetch_remote_key("gamma.test:8448", "k1")

    :ets.delete_all_objects(ServerKeyStore.ets_table())
    assert {:ok, ^pk1} = ServerKeyStore.fetch_remote_key("gamma.test:8448", "k1")

    assert {:error, :unknown_key_id} =
             ServerKeyStore.fetch_remote_key("gamma.test:8448", "unknown")

    assert {:ok, _} = ServerKeyStore.ingest_remote_document("gamma.test:8448", doc2)
    assert {:ok, ^pk2} = ServerKeyStore.fetch_remote_key("gamma.test:8448", "k2")
    assert {:ok, ^pk1} = ServerKeyStore.fetch_remote_key("gamma.test:8448", "k1")

    assert {:error, :invalid_key_document} =
             ServerKeyStore.fetch_remote_key("badjson.test:8448", "k1")

    assert {:error, {:key_fetch_failed, 503}} =
             ServerKeyStore.fetch_remote_key("err.test:8448", "k1")
  end

  test "Config evaluates server_name, delegate_server, allowlist/denylist, capabilities, and peer_allowed?" do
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

  test "Outbox handles enqueue, 403 permanent drop, 500 retry backoff, and final Oban exhaustion",
       %{scenario: scenario} do
    %{owner: owner, workspace: workspace} = bootstrap_scenario(scenario, [0, 1, 2, 3])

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

    assert :ok = Outbox.deliver_by_id(-999_999)

    Application.put_env(:refmd, :federation_transport, fn :put, _, _, _, _ ->
      {:ok, %{status: 403, headers: [], body: ""}}
    end)

    assert :ok = Outbox.deliver_by_id(id1)
    refute Repo.exists?(from(o in "federation_outbox", where: o.id == ^id1))

    Application.put_env(:refmd, :federation_transport, fn :put, _, _, _, _ ->
      {:ok, %{status: 500, headers: [], body: "err"}}
    end)

    assert {:error, _} = Outbox.deliver_by_id(id2)

    assert Repo.one(from(o in "federation_outbox", where: o.id == ^id2, select: o.attempts)) == 1

    job = %Oban.Job{args: %{"outbox_id" => id2}, attempt: 8, max_attempts: 8}
    assert {:error, _} = Outbox.perform(job)
    refute Repo.exists?(from(o in "federation_outbox", where: o.id == ^id2))
  end

  test "FederatedInviteController and handle endpoints validate invite lifecycle and handle claims",
       %{conn: conn, scenario: scenario} do
    %{owner: owner, member: member, workspace: workspace} =
      bootstrap_scenario(scenario, [0, 1, 2, 3])

    owner_user = AccountsFixtures.bound_user_fixture(owner) |> confirm_user!()
    member_user = AccountsFixtures.bound_user_fixture(member) |> confirm_user!()
    unbound = AccountsFixtures.user_fixture()

    assert String.starts_with?(Invites.topic(member), "federated_invites:")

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

    %{"invites" => [listed]} =
      conn
      |> authed_conn(member_user)
      |> get("/api/federated-invites")
      |> json_response(200)

    assert listed["id"] == pending_uuid
    assert listed["inviter_server"] == "beta.test:8448"

    assert build_conn()
           |> authed_conn(unbound)
           |> get("/api/federated-invites")
           |> json_response(200) == %{"invites" => []}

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

    assert build_conn()
           |> authed_conn(member_user)
           |> post("/api/federated-invites/#{pending_uuid}/decline")
           |> response(204)

    assert build_conn()
           |> authed_conn(member_user)
           |> post("/api/federated-invites/#{pending_uuid}/decline")
           |> json_response(404)

    assert {:error, :not_found} = Invites.decline("not-a-uuid", member)
    assert {:error, :not_found} = Invites.accept(Ecto.UUID.generate(), member, <<1>>)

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

    assert {:error, :invalid} = Invites.receive_invite("beta.test:8448", workspace, %{})

    assert {:error, :invalid} =
             Invites.receive_invite("beta.test:8448", workspace, %{
               "invite" => Base.encode64(<<1>>),
               "inviter_account" => ScenarioFixtures.id64(owner),
               "inviter_records" => []
             })
  end
end
