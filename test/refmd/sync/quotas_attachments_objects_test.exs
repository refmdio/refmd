defmodule Refmd.Sync.QuotasAttachmentsObjectsTest do
  use RefmdWeb.ConnCase, async: false

  alias Refmd.{AccountsFixtures, ScenarioFixtures}
  alias Refmd.Sync.{Attachments, ObjectType, Objects, Quotas}

  require ObjectType

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})
    ScenarioFixtures.reset_scope_servers()
    File.rm_rf!(Application.fetch_env!(:refmd, Refmd.Storage)[:root])

    prev_quotas = Application.get_env(:refmd, Quotas)
    prev_att = Application.get_env(:refmd, Attachments)

    on_exit(fn ->
      Application.put_env(:refmd, Quotas, prev_quotas || [])
      Application.put_env(:refmd, Attachments, prev_att || [])
    end)

    %{scenario: ScenarioFixtures.sync_scenario()}
  end

  defp authed_conn(conn, user) do
    conn
    |> Phoenix.ConnTest.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
    |> put_req_header("sec-fetch-site", "same-origin")
  end

  defp bootstrap_workspace(scenario, indices) do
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

  describe "Refmd.Sync.Quotas BVA" do
    test "enforces exact limit-1, limit, limit+1, limit=0, and nil (unlimited) boundaries", %{
      scenario: scenario
    } do
      %{owner: owner, workspace: workspace} = bootstrap_workspace(scenario, [0, 1, 2])
      ws_used = Quotas.workspace_usage(workspace)
      acct_used = Quotas.account_usage(owner)
      assert ws_used > 0
      assert acct_used >= ws_used

      # Table-driven workspace quota BVA
      for {limit, added, expected} <- [
            {nil, 10_000_000, :ok},
            {ws_used + 100, 99, :ok},
            {ws_used + 100, 100, :ok},
            {ws_used + 100, 101, {:error, :quota}},
            {0, 0, {:error, :quota}},
            {0, 1, {:error, :quota}}
          ] do
        Application.put_env(:refmd, Quotas, workspace_bytes: limit, account_bytes: nil)
        assert Quotas.check(:workspace, workspace, added) == expected
      end

      # Table-driven account quota BVA (for both :account and :workspace attributed to owner)
      for {limit, added, expected} <- [
            {acct_used + 50, 49, :ok},
            {acct_used + 50, 50, :ok},
            {acct_used + 50, 51, {:error, :quota}}
          ] do
        Application.put_env(:refmd, Quotas, workspace_bytes: nil, account_bytes: limit)
        assert Quotas.check(:account, owner, added) == expected
        assert Quotas.check(:workspace, workspace, added) == expected
      end

      # Fresh empty scope with limit = 0 allows 0 added, rejects 1 added
      empty_ws = :crypto.strong_rand_bytes(16)
      Application.put_env(:refmd, Quotas, workspace_bytes: 0, account_bytes: nil)
      assert Quotas.check(:workspace, empty_ws, 0) == :ok
      assert Quotas.check(:workspace, empty_ws, 1) == {:error, :quota}

      # limits/0, list_scopes/0, workspaces_attributed_to/1, chunk_bytes_by_workspace/1
      Application.put_env(:refmd, Quotas, workspace_bytes: 123, account_bytes: 456)
      assert Quotas.limits() == %{workspace_bytes: 123, account_bytes: 456}
      assert workspace in Quotas.workspaces_attributed_to(owner)
      assert Quotas.chunk_bytes_by_workspace([]) == %{}
      assert is_list(Quotas.list_scopes())

      # decrement_scope/3 ignores <=0, decrements positive, and clamps at 0; recount_scope restores
      assert :ok = Quotas.decrement_scope(:workspace, workspace, 0)
      assert :ok = Quotas.decrement_scope(:workspace, workspace, 10)
      assert Quotas.workspace_usage(workspace) == ws_used - 10
      assert :ok = Quotas.decrement_scope(:workspace, workspace, ws_used + 10_000)
      assert Quotas.workspace_usage(workspace) == 0
      assert :ok = Quotas.recount_scope(:workspace, workspace)
      assert Quotas.workspace_usage(workspace) == ws_used

      # sync_creator with empty owners is a no-op
      assert :ok = Quotas.sync_creator(workspace, [])
    end
  end

  describe "Refmd.Sync.Attachments and AttachmentController BVA" do
    test "enforces chunk size, chunk index, config bounds, idempotency, and federated caching", %{
      scenario: scenario
    } do
      %{owner: owner, member: member, workspace: workspace} =
        bootstrap_workspace(scenario, [0, 1, 2, 3])

      attachment = :crypto.strong_rand_bytes(16)

      # Configurable max_bytes / max_chunks boundaries
      Application.put_env(:refmd, Attachments, max_bytes: 2 * 1024 * 1024)
      assert Attachments.max_bytes() == 2 * 1024 * 1024
      assert Attachments.max_chunks() == 2

      # Below 1 MiB falls back to default 100 MiB
      Application.put_env(:refmd, Attachments, max_bytes: 1024)
      assert Attachments.max_bytes() == 100 * 1024 * 1024
      assert Attachments.max_chunks() == 100

      Application.put_env(:refmd, Attachments, max_bytes: 2 * 1024 * 1024)
      max_chunk = Attachments.max_chunk()

      # Index boundaries: -1 rejected, 0 allowed, max_chunks-1 allowed, max_chunks rejected
      assert {:error, :too_large} = Attachments.put_chunk(workspace, attachment, -1, "a", owner)
      assert :ok = Attachments.put_chunk(workspace, attachment, 0, <<>>, owner)
      assert :ok = Attachments.put_chunk(workspace, attachment, 1, "x", owner)
      assert {:error, :too_large} = Attachments.put_chunk(workspace, attachment, 2, "x", owner)

      # Size boundaries: exact max_chunk allowed, max_chunk + 1 rejected
      att2 = :crypto.strong_rand_bytes(16)
      exact_max = :binary.copy(<<0x5A>>, max_chunk)
      assert :ok = Attachments.put_chunk(workspace, att2, 0, exact_max, owner)
      assert {:ok, ^exact_max} = Attachments.get_chunk(workspace, att2, 0)

      assert {:error, :too_large} =
               Attachments.put_chunk(workspace, att2, 1, <<exact_max::binary, 0>>, owner)

      # Idempotent re-upload by same uploader with same bytes succeeds; different bytes or uploader forbidden
      assert :ok = Attachments.put_chunk(workspace, attachment, 1, "x", owner)
      assert {:error, :forbidden} = Attachments.put_chunk(workspace, attachment, 1, "y", owner)
      assert {:error, :forbidden} = Attachments.put_chunk(workspace, attachment, 1, "x", member)

      # Once referenced by a manifest, even the original uploader cannot re-upload
      Attachments.mark_referenced(workspace, attachment, 99)
      assert {:error, :forbidden} = Attachments.put_chunk(workspace, attachment, 1, "x", owner)

      # cache_federated_chunk stores and deduplicates on conflict; rejects invalid bounds
      att3 = :crypto.strong_rand_bytes(16)
      assert :ok = Attachments.cache_federated_chunk(workspace, att3, 0, "fed-data", 10)
      assert :ok = Attachments.cache_federated_chunk(workspace, att3, 0, "fed-data", 10)
      assert {:ok, "fed-data"} = Attachments.get_chunk(workspace, att3, 0)

      assert {:error, :too_large} =
               Attachments.cache_federated_chunk(workspace, att3, -1, "bad", 10)

      assert {:error, :too_large} =
               Attachments.cache_federated_chunk(workspace, att3, 0, "bad", 0)

      # Manifest checks with malformed bytes return safe results
      assert :ok = Attachments.check_manifest_bounds(<<1, 2, 3>>)
      assert :ok = Attachments.check_manifest_v2_bounds(<<1, 2, 3>>)
      assert :pending = Attachments.check_manifest(workspace, <<1, 2, 3>>)
      assert :pending = Attachments.check_manifest_v2(workspace, <<1, 2, 3>>)
    end

    test "AttachmentController returns 400, 403, 404, 413, and 507 on error boundaries", %{
      conn: conn,
      scenario: scenario
    } do
      %{owner: owner, workspace: workspace} = bootstrap_workspace(scenario, [0, 1, 2, 3])
      owner_user = AccountsFixtures.bound_user_fixture(owner)
      outsider = AccountsFixtures.bound_user_fixture(:crypto.strong_rand_bytes(16))
      unbound = AccountsFixtures.user_fixture()

      ws64 = ScenarioFixtures.id64(workspace)
      att64 = ScenarioFixtures.id64(:crypto.strong_rand_bytes(16))

      # 400 on invalid workspace/attachment/index params
      assert conn
             |> authed_conn(owner_user)
             |> get("/api/workspaces/bad/attachments/#{att64}/chunks/0")
             |> json_response(400)

      assert build_conn()
             |> authed_conn(owner_user)
             |> get("/api/workspaces/#{ws64}/attachments/#{att64}/chunks/-1")
             |> json_response(400)

      # 403 for non-member and unbound user
      assert build_conn()
             |> authed_conn(outsider)
             |> get("/api/workspaces/#{ws64}/attachments/#{att64}/chunks/0")
             |> json_response(403)

      assert build_conn()
             |> authed_conn(unbound)
             |> put_req_header("content-type", "application/octet-stream")
             |> put("/api/workspaces/#{ws64}/attachments/#{att64}/chunks/0", "hello")
             |> json_response(403)

      # 404 on missing chunk
      assert build_conn()
             |> authed_conn(owner_user)
             |> get("/api/workspaces/#{ws64}/attachments/#{att64}/chunks/0")
             |> json_response(404)

      # 413 on chunk > max_chunk
      oversized = :binary.copy(<<1>>, Attachments.max_chunk() + 1)

      assert build_conn()
             |> authed_conn(owner_user)
             |> put_req_header("content-type", "application/octet-stream")
             |> put("/api/workspaces/#{ws64}/attachments/#{att64}/chunks/0", oversized)
             |> json_response(413)

      # 507 on quota exceeded
      Application.put_env(:refmd, Quotas, workspace_bytes: 1)

      assert build_conn()
             |> authed_conn(owner_user)
             |> put_req_header("content-type", "application/octet-stream")
             |> put("/api/workspaces/#{ws64}/attachments/#{att64}/chunks/0", "hello")
             |> json_response(507)

      # Guest endpoints reject missing/invalid Bearer token with 403
      assert build_conn()
             |> get("/api/guests/workspaces/#{ws64}/attachments/#{att64}/chunks/0")
             |> json_response(403)

      assert build_conn()
             |> put_req_header("authorization", "Bearer invalid-token")
             |> put_req_header("content-type", "application/octet-stream")
             |> put("/api/guests/workspaces/#{ws64}/attachments/#{att64}/chunks/0", "hi")
             |> json_response(403)
    end
  end

  describe "Refmd.Sync.Objects queries and pagination boundaries" do
    test "covers resource_page pagination/byte limits, metadata_page, load_bytes, export rows, and v1 hash lookup",
         %{scenario: scenario} do
      %{owner: owner, member: member, workspace: workspace, resource: resource} =
        bootstrap_workspace(scenario, [0, 1, 2, 3, 4, 5])

      assert {:error, :missing_creation} =
               Objects.apply_workspace_object(nil, ObjectType.update_batch(), <<1>>, [])

      assert Objects.exists?(:workspace, workspace)
      refute Objects.exists?(:workspace, :crypto.strong_rand_bytes(16))
      assert Objects.resource_exists?(workspace, resource)
      refute Objects.resource_exists?(workspace, :crypto.strong_rand_bytes(16))

      # to_unix_ms handles NaiveDateTime, DateTime, and integer
      now = DateTime.utc_now()
      assert Objects.to_unix_ms(now) == DateTime.to_unix(now, :millisecond)
      assert Objects.to_unix_ms(DateTime.to_naive(now)) == DateTime.to_unix(now, :millisecond)
      assert Objects.to_unix_ms(123_456) == 123_456

      # principals & account records
      assert Objects.workspace_principal?(workspace, owner)
      assert Objects.workspace_principal?(workspace, member)
      assert owner in Objects.workspace_principals(workspace)
      assert workspace in Objects.account_workspaces(owner)
      assert Objects.account_record_count(owner) > 0
      assert Objects.account_records(owner, 0) != []
      assert Objects.account_records(owner, 100) == []
      assert is_binary(Objects.account_log_batch(owner))

      # resource_page pagination: tiny max_bytes forces multi-page truncation
      {page1, complete1} = Objects.resource_page(workspace, owner, resource, 0, 100, 1)
      assert length(page1) == 1
      refute complete1

      # Full resource_page completes
      {all_res, complete_all} =
        Objects.resource_page(workspace, owner, resource, 0, 100, 4 * 1024 * 1024)

      assert length(all_res) >= 1
      assert complete_all

      # Empty resource_page
      assert {[], true} =
               Objects.resource_page(
                 workspace,
                 owner,
                 :crypto.strong_rand_bytes(16),
                 0,
                 100,
                 1024
               )

      # metadata_page + load_bytes (including empty list)
      assert Objects.load_bytes([]) == []
      meta = Objects.metadata_page(:workspace, workspace, 0, 2)
      assert length(meta) == 2
      loaded = Objects.load_bytes(meta)
      assert Enum.all?(loaded, &is_binary(&1.bytes))

      # workspace_export_page truncation detection (limit=1 returns limit+1=2 rows) and cursor pagination
      page1 = Objects.workspace_export_page(workspace, 0, 1)
      assert length(page1) == 2
      [{first_pos, _, _}, {second_pos, _, _}] = page1
      assert second_pos > first_pos
      page2 = Objects.workspace_export_page(workspace, first_pos, 1)
      assert hd(page2) |> elem(0) == second_pos

      # workspace_auth_entries + workspace_entries_by_hashes (exercises v1 fallback)
      auth_entries = Objects.workspace_auth_entries(workspace)
      assert length(auth_entries) >= 2
      {_pos, _stored, _type, first_bytes, _accts} = hd(auth_entries)
      {:ok, %{entry_hash: h1}} = Refmd.Protocol.authorization_entry_v1_info(first_bytes)
      by_hash = Objects.workspace_entries_by_hashes(workspace, [h1])
      assert Map.has_key?(by_hash, h1)

      refute Objects.entry_hash_exists?(workspace, :binary.copy(<<0>>, 48))
      assert is_list(Objects.workspace_manifest_objects(workspace))
    end
  end
end
