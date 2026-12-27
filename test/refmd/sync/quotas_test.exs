defmodule Refmd.Sync.QuotasTest do
  use Refmd.DataCase, async: false

  alias Refmd.Sync.{Quotas, Scopes}

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})

    Refmd.ScenarioFixtures.reset_scope_servers()

    previous = Application.get_env(:refmd, Quotas)
    on_exit(fn -> Application.put_env(:refmd, Quotas, previous || []) end)
    %{scenario: Refmd.ScenarioFixtures.sync_scenario()}
  end

  defp submit(step, owner) do
    kind = String.to_existing_atom(step["scope"])
    id = Base.decode64!(step["id"])
    principal = if kind == :account, do: id, else: owner
    Scopes.submit(kind, id, Base.decode64!(step["submission"]), principal)
  end

  test "submissions beyond a workspace or account quota are rejected", %{scenario: scenario} do
    owner = Base.decode64!(scenario["owner"])
    workspace = Base.decode64!(scenario["workspace"])
    [owner_creation, member_creation, creation, add | _] = scenario["steps"]

    assert {:ok, _} = submit(owner_creation, owner)
    assert {:ok, _} = submit(member_creation, owner)
    assert {:ok, _} = submit(creation, owner)

    used = Quotas.workspace_usage(workspace)
    assert used > 0
    assert Quotas.account_usage(owner) > used

    Application.put_env(:refmd, Quotas, workspace_bytes: used + 10)
    assert {:error, %{reason: :quota}} = submit(add, owner)

    Application.put_env(:refmd, Quotas, account_bytes: Quotas.account_usage(owner) + 10)
    assert {:error, %{reason: :quota}} = submit(add, owner)

    Application.put_env(:refmd, Quotas, [])
    assert {:ok, _} = submit(add, owner)

    before = Quotas.workspace_usage(workspace)
    Quotas.recount()
    assert Quotas.workspace_usage(workspace) == before
  end

  test "sync_creator transfers quota attribution when creator is no longer an owner", %{
    scenario: scenario
  } do
    owner = Base.decode64!(scenario["owner"])
    member = Base.decode64!(scenario["member"])
    workspace = Base.decode64!(scenario["workspace"])
    [owner_creation, member_creation, creation, add | _] = scenario["steps"]

    assert {:ok, _} = submit(owner_creation, owner)
    assert {:ok, _} = submit(member_creation, owner)
    assert {:ok, _} = submit(creation, owner)
    assert {:ok, _} = submit(add, owner)

    assert Quotas.workspace_creator(workspace) == owner
    assert Quotas.workspaces_usage_and_creators([]) == %{}
    unknown_ws = :crypto.strong_rand_bytes(16)
    batched = Quotas.workspaces_usage_and_creators([workspace, unknown_ws])
    assert batched[workspace] == %{bytes_used: Quotas.workspace_usage(workspace), creator: owner}
    assert batched[unknown_ws] == %{bytes_used: 0, creator: nil}
    owner_before = Quotas.account_usage(owner)
    member_before = Quotas.account_usage(member)

    # While owner remains an owner, sync_creator keeps creator unchanged.
    assert :ok = Quotas.sync_creator(workspace, [owner, member])
    assert Quotas.workspace_creator(workspace) == owner

    # Once owner leaves/demotes so only member is an owner, quota moves to member.
    assert :ok = Quotas.sync_creator(workspace, [member])
    assert Quotas.workspace_creator(workspace) == member
    assert Quotas.account_usage(owner) < owner_before
    assert Quotas.account_usage(member) > member_before
  end

  test "Retention.Cleanup decrements scopes.bytes accurately in O(deleted) across delete_resource, delete_messages, cleanup_deleted_workspace, and cleanup_account_scope",
       %{scenario: scenario} do
    import Ecto.Query
    alias Refmd.Repo
    alias Refmd.Sync.Retention

    owner = Base.decode64!(scenario["owner"])
    workspace = Base.decode64!(scenario["workspace"])
    resource = Base.decode64!(scenario["resource"])

    for index <- [0, 1, 2, 3, 4, 5, 9] do
      assert {:ok, _} = submit(Enum.at(scenario["steps"], index), owner)
    end

    ws_before = Quotas.workspace_usage(workspace)
    assert ws_before > 0

    # 1. delete_resource decrements exact redacted object bytes without full recount
    assert :ok = Retention.delete_resource(workspace, resource)
    ws_after_resource = Quotas.workspace_usage(workspace)
    assert ws_after_resource < ws_before
    Quotas.recount_scope(:workspace, workspace)
    assert Quotas.workspace_usage(workspace) == ws_after_resource

    # 2. delete_messages decrements exact redacted ephemeral message bytes across multiple scopes
    now = DateTime.utc_now()
    expired_at = DateTime.add(now, -31, :day)
    notif_bytes = :binary.copy(<<0x77>>, 128)
    enroll_bytes = :binary.copy(<<0x66>>, 96)
    acct_before_ephemeral = Quotas.account_usage(owner)

    Repo.insert_all("objects", [
      %{
        scope_kind: "workspace",
        scope_id: workspace,
        position: 9_001,
        object_type: 45,
        bytes: notif_bytes,
        digest: :crypto.hash(:sha384, "notif-9001"),
        stored_at: expired_at
      },
      %{
        scope_kind: "account",
        scope_id: owner,
        position: 9_001,
        object_type: 4,
        bytes: enroll_bytes,
        digest: :crypto.hash(:sha384, "enroll-9001"),
        stored_at: expired_at
      }
    ])

    from(s in "scopes", where: s.kind == "workspace" and s.scope_id == ^workspace)
    |> Repo.update_all(inc: [bytes: byte_size(notif_bytes)], set: [last_position: 9_001])

    from(s in "scopes", where: s.kind == "account" and s.scope_id == ^owner)
    |> Repo.update_all(inc: [bytes: byte_size(enroll_bytes)], set: [last_position: 9_001])

    assert Quotas.workspace_usage(workspace) == ws_after_resource + 128
    assert Quotas.account_usage(owner) == acct_before_ephemeral + 128 + 96
    assert :ok = Retention.Cleanup.delete_messages(now)
    assert Quotas.workspace_usage(workspace) == ws_after_resource
    assert Quotas.account_usage(owner) == acct_before_ephemeral
    # Idempotent if mark_deleted is ever run when rows are already deleted
    assert :ok = Retention.Cleanup.delete_messages(now)
    assert Quotas.workspace_usage(workspace) == ws_after_resource
    assert Quotas.account_usage(owner) == acct_before_ephemeral

    # 3. cleanup_account_scope decrements non-account_record bytes on referenced accounts
    backup_bytes = :binary.copy(<<0x88>>, 256)

    Repo.insert_all("objects", [
      %{
        scope_kind: "account",
        scope_id: owner,
        position: 9_002,
        object_type: 2,
        bytes: backup_bytes,
        digest: :crypto.hash(:sha384, "backup-9002"),
        stored_at: now
      }
    ])

    from(s in "scopes", where: s.kind == "account" and s.scope_id == ^owner)
    |> Repo.update_all(inc: [bytes: byte_size(backup_bytes)], set: [last_position: 9_002])

    non_record_bytes =
      Repo.one!(
        from(o in "objects",
          where: o.scope_kind == "account" and o.scope_id == ^owner and o.object_type != 1,
          select: type(coalesce(sum(fragment("octet_length(?)", o.bytes)), 0), :integer)
        )
      )

    assert non_record_bytes >= 256
    acct_with_backup = Quotas.account_usage(owner)
    assert :ok = Retention.cleanup_account_scope(owner)
    acct_after_cleanup = Quotas.account_usage(owner)
    assert acct_after_cleanup == acct_with_backup - non_record_bytes
    Quotas.recount_scope(:account, owner)
    assert Quotas.account_usage(owner) == acct_after_cleanup

    # 4. cleanup_deleted_workspace decrements remaining content bytes to match recount_scope
    content_bytes = :binary.copy(<<0x99>>, 512)

    Repo.insert_all("objects", [
      %{
        scope_kind: "workspace",
        scope_id: workspace,
        position: 9_003,
        object_type: 40,
        bytes: content_bytes,
        digest: :crypto.hash(:sha384, "content-9003"),
        stored_at: now
      }
    ])

    from(s in "scopes", where: s.kind == "workspace" and s.scope_id == ^workspace)
    |> Repo.update_all(inc: [bytes: byte_size(content_bytes)], set: [last_position: 9_003])

    assert Quotas.workspace_usage(workspace) == ws_after_resource + 512
    assert :ok = Retention.cleanup_deleted_workspace(workspace, now)
    ws_after_delete = Quotas.workspace_usage(workspace)
    assert Quotas.workspace_usage(workspace) <= ws_after_resource
    Quotas.recount_scope(:workspace, workspace)
    assert Quotas.workspace_usage(workspace) == ws_after_delete
  end

  test "enforces exact limit-1, limit, limit+1, zero, and nil boundaries and batch reassign_creators/1",
       %{scenario: scenario} do
    owner = Base.decode64!(scenario["owner"])
    member = Base.decode64!(scenario["member"])
    workspace = Base.decode64!(scenario["workspace"])

    for idx <- [0, 1, 2] do
      assert {:ok, _} = submit(Enum.at(scenario["steps"], idx), owner)
    end

    ws_used = Quotas.workspace_usage(workspace)
    acct_used = Quotas.account_usage(owner)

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

    for {limit, added, expected} <- [
          {acct_used + 50, 49, :ok},
          {acct_used + 50, 50, :ok},
          {acct_used + 50, 51, {:error, :quota}}
        ] do
      Application.put_env(:refmd, Quotas, workspace_bytes: nil, account_bytes: limit)
      assert Quotas.check(:account, owner, added) == expected
      assert Quotas.check(:workspace, workspace, added) == expected
    end

    empty_ws = :crypto.strong_rand_bytes(16)
    Application.put_env(:refmd, Quotas, workspace_bytes: 0, account_bytes: nil)
    assert Quotas.check(:workspace, empty_ws, 0) == :ok
    assert Quotas.check(:workspace, empty_ws, 1) == {:error, :quota}

    Application.put_env(:refmd, Quotas, workspace_bytes: 123, account_bytes: 456)
    assert Quotas.limits() == %{workspace_bytes: 123, account_bytes: 456}
    assert workspace in Quotas.workspaces_attributed_to(owner)
    assert Quotas.chunk_bytes_by_workspace([]) == %{}
    assert is_list(Quotas.list_scopes())

    assert :ok = Quotas.decrement_scope(:workspace, workspace, 0)
    assert :ok = Quotas.decrement_scope(:workspace, workspace, 10)
    assert Quotas.workspace_usage(workspace) == ws_used - 10
    assert :ok = Quotas.decrement_scope(:workspace, workspace, ws_used + 10_000)
    assert Quotas.workspace_usage(workspace) == 0
    assert :ok = Quotas.recount_scope(:workspace, workspace)
    assert Quotas.workspace_usage(workspace) == ws_used
    assert :ok = Quotas.sync_creator(workspace, [])

    # Batch reassign_creators/1 handles empty list, transfer to new creator, and clearing creator (nil)
    assert :ok = Quotas.reassign_creators([])
    assert :ok = Quotas.reassign_creators([{workspace, member}])
    assert Quotas.workspace_creator(workspace) == member
    assert :ok = Quotas.reassign_creators([{workspace, nil}])
    assert Quotas.workspace_creator(workspace) == nil
  end
end
