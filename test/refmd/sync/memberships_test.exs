defmodule Refmd.Sync.MembershipsTest do
  use Refmd.DataCase, async: false

  alias Refmd.Sync.{Memberships, Scopes}

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})

    for {_, pid, _, _} <- DynamicSupervisor.which_children(Refmd.Sync.ScopeSupervisor) do
      DynamicSupervisor.terminate_child(Refmd.Sync.ScopeSupervisor, pid)
    end

    scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()
    %{scenario: scenario}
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
      Refmd.Perf.ServerBench.Helpers.capture_sql_queries(fn ->
        assert Objects.account_workspaces(acct) == [ws]
      end)

    plan_acct = Refmd.Perf.ServerBench.Helpers.explain_objects_selects(captured_acct)
    refute plan_acct.seq_scan
    assert plan_acct.scan_node == "Bitmap Heap Scan"
    assert plan_acct.index_name == "objects_workspace_auth_account_ids_gin_index"
    assert plan_acct.rows_filtered == 0

    fresh_acct = :crypto.strong_rand_bytes(16)

    {_, captured_list} =
      Refmd.Perf.ServerBench.Helpers.capture_sql_queries(fn ->
        assert Memberships.list(fresh_acct) == []
      end)

    plan_list = Refmd.Perf.ServerBench.Helpers.explain_objects_selects(captured_list)
    refute plan_list.seq_scan
    assert plan_list.scan_node == "Bitmap Heap Scan"
    assert plan_list.index_name == "objects_workspace_auth_account_ids_gin_index"
    assert plan_list.rows_filtered == 0
  end
end
