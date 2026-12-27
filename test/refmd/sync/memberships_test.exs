defmodule Refmd.Sync.MembershipsTest do
  use Refmd.DataCase, async: false

  alias Refmd.Sync.{Memberships, Scopes}

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})

    Refmd.ScenarioFixtures.reset_scope_servers()

    %{scenario: Refmd.ScenarioFixtures.sync_scenario()}
  end

  test "lists the workspaces of an account and announces changes", %{scenario: scenario} do
    owner = Base.decode64!(scenario["owner"])
    member = Base.decode64!(scenario["member"])
    workspace = Base.decode64!(scenario["workspace"])
    [owner_creation, member_creation, creation, add | _] = scenario["steps"]

    submit = fn step, principal ->
      kind = String.to_existing_atom(step["scope"])

      Scopes.submit(
        kind,
        Base.decode64!(step["id"]),
        Base.decode64!(step["submission"]),
        principal
      )
    end

    {:ok, _} = submit.(owner_creation, owner)
    {:ok, _} = submit.(member_creation, member)
    {:ok, _} = submit.(creation, owner)
    assert Memberships.list(owner) == [workspace]
    assert Memberships.list(member) == []

    Phoenix.PubSub.subscribe(Refmd.PubSub, Memberships.topic(member))
    {:ok, _} = submit.(add, owner)
    assert_receive :memberships_changed
    assert Memberships.list(member) == [workspace]
  end

  test "uses partial GIN index on objects.account_ids without Seq Scan" do
    alias Refmd.Repo
    alias Refmd.Sync.{Objects, Retention}

    acct = :crypto.strong_rand_bytes(16)
    other_acct = :crypto.strong_rand_bytes(16)
    ws = :crypto.strong_rand_bytes(16)
    res = :crypto.strong_rand_bytes(16)
    now = DateTime.utc_now()
    payload = :binary.copy(<<0xA5, 0x5A, 0x3C, 0xC3>>, 256)

    Repo.insert_all(
      "scopes",
      [
        %{kind: "workspace", scope_id: ws, last_position: 1_000},
        %{kind: "account", scope_id: acct, last_position: 1}
      ],
      on_conflict: :nothing
    )

    auth_row = %{
      scope_kind: "workspace",
      scope_id: ws,
      position: 1,
      object_type: 32,
      bytes: payload,
      digest: :crypto.hash(:sha256, <<ws::binary, 1::64>>),
      stored_at: now,
      resource_id: nil,
      resource_ids: [],
      signer_certificate: nil,
      header_sequence: nil,
      account_ids: [acct, other_acct]
    }

    content_rows =
      for pos <- 2..1_000 do
        %{
          scope_kind: "workspace",
          scope_id: ws,
          position: pos,
          object_type: 40,
          bytes: payload,
          digest: :crypto.hash(:sha256, <<ws::binary, pos::64>>),
          stored_at: now,
          resource_id: res,
          resource_ids: [res],
          signer_certificate: nil,
          header_sequence: nil,
          account_ids: []
        }
      end

    Enum.chunk_every([auth_row | content_rows], 500)
    |> Enum.each(&Repo.insert_all("objects", &1))

    Repo.query!("ANALYZE objects")

    assert Objects.workspace_principal?(ws, acct)
    refute Objects.workspace_principal?(ws, :crypto.strong_rand_bytes(16))
    assert Objects.account_workspaces(acct) == [ws]
    assert Retention.Cleanup.cleanup_account_scope(acct) == :ok

    for _ <- 1..8, do: Objects.account_workspaces(acct)

    {_, captured_acct} =
      Refmd.SqlHelpers.capture_sql_queries(fn ->
        assert Objects.account_workspaces(acct) == [ws]
      end)

    plan_acct = Refmd.SqlHelpers.explain_objects_selects(captured_acct)
    refute plan_acct.seq_scan
    assert plan_acct.scan_node == "Bitmap Heap Scan"
    assert plan_acct.index_name == "objects_workspace_auth_account_ids_gin_index"
    assert plan_acct.rows_filtered == 0

    fresh_acct = :crypto.strong_rand_bytes(16)

    {_, captured_list} =
      Refmd.SqlHelpers.capture_sql_queries(fn ->
        assert Memberships.list(fresh_acct) == []
      end)

    plan_list = Refmd.SqlHelpers.explain_objects_selects(captured_list)
    refute plan_list.seq_scan
    assert plan_list.scan_node == "Bitmap Heap Scan"
    assert plan_list.index_name == "objects_workspace_auth_account_ids_gin_index"
    assert plan_list.rows_filtered == 0
  end

  test "uses new objects indexes for workspace_principals, resource_page, resource_exists?, link coverage, and ephemeral cleanup" do
    alias Refmd.Repo
    alias Refmd.Sync.{Guests, Objects}
    alias Refmd.Sync.Retention.Cleanup

    acct = :crypto.strong_rand_bytes(16)
    other_acct = :crypto.strong_rand_bytes(16)
    ws = :crypto.strong_rand_bytes(16)
    bulk_res = :crypto.strong_rand_bytes(16)
    target_res = :crypto.strong_rand_bytes(16)
    shared_res_2 = :crypto.strong_rand_bytes(16)
    link_a = :crypto.strong_rand_bytes(16)
    link_b = :crypto.strong_rand_bytes(16)
    now = DateTime.utc_now()
    expired_at = DateTime.add(now, -31, :day)
    payload = :binary.copy(<<0xA5, 0x5A, 0x3C, 0xC3>>, 256)

    Repo.insert_all(
      "scopes",
      [%{kind: "workspace", scope_id: ws, last_position: 1_755}],
      on_conflict: :nothing
    )

    auth_row = %{
      scope_kind: "workspace",
      scope_id: ws,
      position: 1,
      object_type: 32,
      bytes: payload,
      digest: :crypto.hash(:sha256, <<ws::binary, 1::64>>),
      stored_at: now,
      resource_id: nil,
      resource_ids: [],
      link: nil,
      account_ids: [acct, other_acct]
    }

    bulk_rows =
      for pos <- 2..1_500 do
        %{
          scope_kind: "workspace",
          scope_id: ws,
          position: pos,
          object_type: 40,
          bytes: payload,
          digest: :crypto.hash(:sha256, <<ws::binary, pos::64>>),
          stored_at: now,
          resource_id: bulk_res,
          resource_ids: [bulk_res],
          link: nil,
          account_ids: []
        }
      end

    special_rows = [
      %{
        scope_kind: "workspace",
        scope_id: ws,
        position: 1_501,
        object_type: 41,
        bytes: payload,
        digest: :crypto.hash(:sha256, <<ws::binary, 1_501::64>>),
        stored_at: now,
        resource_id: target_res,
        resource_ids: [target_res],
        link: nil,
        account_ids: []
      },
      %{
        scope_kind: "workspace",
        scope_id: ws,
        position: 1_502,
        object_type: 37,
        bytes: payload,
        digest: :crypto.hash(:sha256, <<ws::binary, 1_502::64>>),
        stored_at: now,
        resource_id: nil,
        resource_ids: [target_res, shared_res_2],
        link: link_a,
        account_ids: []
      },
      %{
        scope_kind: "workspace",
        scope_id: ws,
        position: 1_503,
        object_type: 37,
        bytes: payload,
        digest: :crypto.hash(:sha256, <<ws::binary, 1_503::64>>),
        stored_at: now,
        resource_id: nil,
        resource_ids: [shared_res_2],
        link: link_b,
        account_ids: []
      },
      %{
        scope_kind: "workspace",
        scope_id: ws,
        position: 1_504,
        object_type: 45,
        bytes: payload,
        digest: :crypto.hash(:sha256, <<ws::binary, 1_504::64>>),
        stored_at: expired_at,
        resource_id: nil,
        resource_ids: [],
        link: nil,
        account_ids: []
      },
      %{
        scope_kind: "workspace",
        scope_id: ws,
        position: 1_505,
        object_type: 45,
        bytes: payload,
        digest: :crypto.hash(:sha256, <<ws::binary, 1_505::64>>),
        stored_at: now,
        resource_id: nil,
        resource_ids: [],
        link: nil,
        account_ids: []
      }
    ]

    other_link_rows =
      for idx <- 1..250 do
        other_link = :crypto.strong_rand_bytes(16)
        other_res = :crypto.strong_rand_bytes(16)
        pos = 1_505 + idx

        %{
          scope_kind: "workspace",
          scope_id: ws,
          position: pos,
          object_type: 37,
          bytes: payload,
          digest: :crypto.hash(:sha256, <<ws::binary, pos::64>>),
          stored_at: now,
          resource_id: nil,
          resource_ids: [other_res],
          link: other_link,
          account_ids: []
        }
      end

    ([auth_row | bulk_rows] ++ special_rows ++ other_link_rows)
    |> Enum.chunk_every(500)
    |> Enum.each(&Repo.insert_all("objects", &1))

    Repo.query!("ANALYZE objects")

    # 1. workspace_principals uses objects_scope_type_position_index
    {principals, cap_principals} =
      Refmd.SqlHelpers.capture_sql_queries(fn ->
        Objects.workspace_principals(ws)
      end)

    assert Enum.sort(principals) == Enum.sort([acct, other_acct])
    plan_principals = Refmd.SqlHelpers.explain_objects_selects(cap_principals)
    refute plan_principals.seq_scan
    assert plan_principals.index_name == "objects_scope_type_position_index"
    assert plan_principals.rows_filtered == 0

    # 2. resource_page + resource_exists? use objects_workspace_resource_ids_gin_index
    assert Objects.resource_exists?(ws, target_res)
    refute Objects.resource_exists?(ws, :crypto.strong_rand_bytes(16))

    {{page_objs, complete?}, cap_res_page} =
      Refmd.SqlHelpers.capture_sql_queries(fn ->
        Objects.resource_page(ws, acct, target_res, 0)
      end)

    assert complete?
    # Both position 1501 (SnapshotV2) and position 1502 (LinkKeysV2) reference target_res
    assert Enum.map(page_objs, &elem(&1, 0)) == [1_501, 1_502]
    plan_res_page = Refmd.SqlHelpers.explain_objects_selects(cap_res_page)
    refute plan_res_page.seq_scan
    assert plan_res_page.index_name == "objects_workspace_resource_ids_gin_index"
    assert plan_res_page.rows_filtered == 0

    # Empty page short-circuits without a second SELECT by id
    assert {[], true} = Objects.resource_page(ws, acct, target_res, 2_000)

    # 3. Guests.covered_resources and Guests.covering_links (0, 1, and multi-resource partial overlap!)
    {covered_a, cap_covered} =
      Refmd.SqlHelpers.capture_sql_queries(fn ->
        Guests.covered_resources(ws, link_a)
      end)

    assert covered_a == MapSet.new([target_res, shared_res_2])
    plan_covered = Refmd.SqlHelpers.explain_objects_selects(cap_covered)
    refute plan_covered.seq_scan
    assert plan_covered.index_name == "objects_workspace_link_position_index"
    assert plan_covered.rows_filtered == 0

    assert Guests.covered_resources(ws, link_b) == MapSet.new([shared_res_2])
    assert Guests.covering_links(ws, MapSet.new()) == MapSet.new()
    assert Guests.covering_links(ws, MapSet.new([target_res])) == MapSet.new([link_a])

    # link_b only covers shared_res_2 (partial overlap with {target_res, shared_res_2}) and MUST be included!
    {covering, cap_covering} =
      Refmd.SqlHelpers.capture_sql_queries(fn ->
        Guests.covering_links(ws, MapSet.new([target_res, shared_res_2]))
      end)

    assert covering == MapSet.new([link_a, link_b])
    plan_covering = Refmd.SqlHelpers.explain_objects_selects(cap_covering)
    refute plan_covering.seq_scan
    assert plan_covering.index_name == "objects_workspace_resource_ids_gin_index"
    # GIN `&&` fetches only the 3 rows referencing {target_res, shared_res_2}
    # (1501 SnapshotV2, 1502 LinkKeysV2, 1503 LinkKeysV2) and filters the 1 non-link SnapshotV2 row.
    assert plan_covering.rows_filtered == 1

    # Large 10,000-resource covering_links lookup passes as a single bytea[] bind parameter
    large_resources =
      1..10_000
      |> Enum.map(&<<&1::64, 0xCAFEBABE::64>>)
      |> Kernel.++([target_res])
      |> MapSet.new()

    assert Guests.covering_links(ws, large_resources) == MapSet.new([link_a])

    # 4. Ephemeral cleanup cutoff lookup uses objects_ephemeral_stored_at_index
    {expired_ids, cap_ephemeral} =
      Refmd.SqlHelpers.capture_sql_queries(fn ->
        Cleanup.expired_message_ids(now)
      end)

    assert length(expired_ids) == 1
    plan_ephemeral = Refmd.SqlHelpers.explain_objects_selects(cap_ephemeral)
    refute plan_ephemeral.seq_scan
    assert plan_ephemeral.index_name == "objects_ephemeral_stored_at_index"
    assert plan_ephemeral.rows_filtered == 0
  end

  test "returns empty owners, empty member_set, and false member? for nonexistent workspace, and member_set for active workspace",
       %{scenario: scenario} do
    unknown_ws = :crypto.strong_rand_bytes(16)
    assert Memberships.owners(unknown_ws) == []
    assert Memberships.member_set(unknown_ws) == MapSet.new()
    refute Memberships.member?(unknown_ws, :crypto.strong_rand_bytes(16))

    owner = Base.decode64!(scenario["owner"])
    member = Base.decode64!(scenario["member"])
    workspace = Base.decode64!(scenario["workspace"])

    for idx <- [0, 1, 2, 3] do
      {:ok, _} = Refmd.ScenarioFixtures.submit_step(Enum.at(scenario["steps"], idx), owner)
    end

    assert Memberships.member_set(workspace) == MapSet.new([owner, member])
  end
end
