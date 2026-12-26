defmodule Refmd.Sync.ScopeServerTest do
  use Refmd.DataCase, async: false

  import Ecto.Query

  alias Refmd.{Protocol, Repo, ScenarioFixtures, V2Fixtures}
  alias Refmd.Sync.{Codec, ObjectType, Scopes, ScopeServer, ScopeStore}

  require ObjectType

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})
    ScenarioFixtures.reset_scope_servers()
    %{scenario: ScenarioFixtures.sync_scenario()}
  end

  test "returns nil view for nonexistent workspace and checkpoints cleanly on idle timeout", %{
    scenario: scenario
  } do
    owner = Base.decode64!(scenario["owner"])
    workspace = Base.decode64!(scenario["workspace"])

    for idx <- [0, 1, 2, 3] do
      {:ok, _} = ScenarioFixtures.submit_step(Enum.at(scenario["steps"], idx), owner)
    end

    assert {:ok, nil} = Scopes.view(:workspace, :crypto.strong_rand_bytes(16))

    [{pid, _}] = Registry.lookup(Refmd.Sync.Registry, {:workspace, workspace})
    send(pid, {:account_updated, :crypto.strong_rand_bytes(16)})
    send(pid, {:EXIT, self(), :normal})
    assert Process.alive?(pid)

    ref = Process.monitor(pid)
    send(pid, :timeout)
    assert_receive {:DOWN, ^ref, :process, ^pid, :normal}
  end

  test "catches up warm account and workspace ScopeServers when another node advances PostgreSQL" do
    owner = V2Fixtures.build_account(1)
    [owner_dev] = owner.devices
    [auth_rec, dev_rec] = owner.records

    # Submit only record 0 (authority) so the account ScopeServer is warm at position 1
    sub0 = Codec.encode_submission([{ObjectType.account_record(), auth_rec}])
    assert {:ok, [1]} = Scopes.submit(:account, owner.id, sub0, owner.id)

    # Simulate another node inserting record 1 (device cert) directly into PostgreSQL
    now = DateTime.utc_now()

    Repo.insert_all("objects", [
      %{
        scope_kind: "account",
        scope_id: owner.id,
        position: 2,
        object_type: ObjectType.account_record(),
        bytes: dev_rec,
        digest: :crypto.hash(:sha384, dev_rec),
        stored_at: now
      }
    ])

    from(s in "scopes", where: s.kind == "account" and s.scope_id == ^owner.id)
    |> Repo.update_all(set: [last_position: 2])

    # Warm ScopeServer catches up from position 1 -> 2
    assert {:ok, acct_view} = Scopes.view(:account, owner.id)
    assert is_binary(Protocol.account_view_fingerprint(acct_view))

    # Create workspace at position 1
    ws = :crypto.strong_rand_bytes(16)
    {create_sub, head_hash, _wk_id} = V2Fixtures.build_create_workspace(ws, owner, owner_dev)
    assert {:ok, [1]} = Scopes.submit(:workspace, ws, create_sub, owner.id)

    # Create a second account and simulate another node appending AcceptInvite directly to DB
    invitee = V2Fixtures.build_account(1)
    [invitee_dev] = invitee.devices
    assert {:ok, _} = Scopes.submit(:account, invitee.id, invitee.initial_submission, invitee.id)

    {invite_bytes, _} =
      V2Fixtures.build_federated_invite(ws, owner, owner_dev, invitee, [head_hash])

    {accept_entry, entry_hash} =
      V2Fixtures.build_accept_invite(ws, [head_hash], invite_bytes, invitee, invitee_dev)

    Repo.insert_all("objects", [
      %{
        scope_kind: "workspace",
        scope_id: ws,
        position: 2,
        object_type: ObjectType.authorization_entry_v2(),
        bytes: accept_entry,
        digest: :crypto.hash(:sha384, accept_entry),
        entry_hash: entry_hash,
        account_ids: [invitee.id],
        stored_at: now
      }
    ])

    from(s in "scopes", where: s.kind == "workspace" and s.scope_id == ^ws)
    |> Repo.update_all(set: [last_position: 2])

    # Warm workspace ScopeServer discovers new_accounts, subscribes, and replays delta!
    assert {:ok, ws_view} = Scopes.view(:workspace, ws)
    members = Protocol.federated_workspace_view_state(ws_view).members
    assert Enum.any?(members, fn {acct, _role, _perms} -> acct == invitee.id end)
  end

  test "restores account checkpoint with trailing delta and advances checkpoint position" do
    owner = V2Fixtures.build_account(1)
    [auth_rec, dev_rec] = owner.records

    sub0 = Codec.encode_submission([{ObjectType.account_record(), auth_rec}])
    assert {:ok, [1]} = Scopes.submit(:account, owner.id, sub0, owner.id)
    assert :ok = Scopes.stop(:account, owner.id)
    assert ScopeStore.load_checkpoint(:account, owner.id).position == 1

    # Append record 1 directly in DB while ScopeServer is stopped (delta after checkpoint)
    now = DateTime.utc_now()

    Repo.insert_all("objects", [
      %{
        scope_kind: "account",
        scope_id: owner.id,
        position: 2,
        object_type: ObjectType.account_record(),
        bytes: dev_rec,
        digest: :crypto.hash(:sha384, dev_rec),
        stored_at: now
      }
    ])

    from(s in "scopes", where: s.kind == "account" and s.scope_id == ^owner.id)
    |> Repo.update_all(set: [last_position: 2])

    # Waking restores checkpoint at pos 1, applies delta at pos 2, and persists updated checkpoint
    assert {:ok, _view} = Scopes.view(:account, owner.id)
    assert ScopeStore.load_checkpoint(:account, owner.id).position == 2

    # Stop, advance last_position with a non-state object (no state delta), wake -> advances checkpoint pos
    assert :ok = Scopes.stop(:account, owner.id)

    Repo.insert_all("objects", [
      %{
        scope_kind: "account",
        scope_id: owner.id,
        position: 3,
        object_type: ObjectType.enrollment_request(),
        bytes: <<1, 2, 3>>,
        digest: :crypto.hash(:sha384, <<1, 2, 3>>),
        stored_at: now
      }
    ])

    from(s in "scopes", where: s.kind == "account" and s.scope_id == ^owner.id)
    |> Repo.update_all(set: [last_position: 3])

    assert {:ok, _view} = Scopes.view(:account, owner.id)
    assert ScopeStore.load_checkpoint(:account, owner.id).position == 3
  end

  test "handles Storage error paths: too_large, pending non-creation, invalid creation tail, federated nil principal, and stale retry" do
    owner = V2Fixtures.build_account(1)
    [owner_dev] = owner.devices
    assert {:ok, _} = Scopes.submit(:account, owner.id, owner.initial_submission, owner.id)

    ws = :crypto.strong_rand_bytes(16)

    # 1. Oversized submission -> :too_large
    huge = <<Codec.max_submission() + 1::32, 0::8>>
    assert {:error, %{reason: :too_large}} = Scopes.submit(:workspace, ws, huge, owner.id)

    # 2. Non-creation object on empty workspace -> :pending
    non_create = Codec.encode_submission([{ObjectType.update_batch_v2(), <<1, 2, 3>>}])
    assert {:error, %{reason: :pending}} = Scopes.submit(:workspace, ws, non_create, owner.id)

    # 3. Creation batch with invalid second object -> rejected at index 1
    {create_sub, _head_hash, _wk_id} = V2Fixtures.build_create_workspace(ws, owner, owner_dev)
    {:ok, [{create_type, create_bytes}]} = Codec.decode_submission(create_sub)

    bad_tail_sub =
      Codec.encode_submission([
        {create_type, create_bytes},
        {ObjectType.update_batch_v2(), <<0, 1, 2>>}
      ])

    assert {:error, %{index: 1}} = Scopes.submit(:workspace, ws, bad_tail_sub, owner.id)

    # 4. Federated creation with principal = nil loads referenced account views and succeeds
    assert {:ok, [1]} =
             ScopeServer.submit_federated(:workspace, ws, create_sub, nil, "beta.test:8448")

    # 5. Stale position retry: bump last_position behind warm ScopeServer's back, then submit valid entry
    invitee = V2Fixtures.build_account(1)
    [invitee_dev] = invitee.devices
    assert {:ok, _} = Scopes.submit(:account, invitee.id, invitee.initial_submission, invitee.id)

    {:ok, ws_view} = Scopes.view(:workspace, ws)
    [head] = Protocol.federated_workspace_view_state(ws_view).heads

    {invite_bytes, _} = V2Fixtures.build_federated_invite(ws, owner, owner_dev, invitee, [head])

    {accept_entry, _} =
      V2Fixtures.build_accept_invite(ws, [head], invite_bytes, invitee, invitee_dev)

    # Bump last_position in DB so warm server's state.position (1) != last (2)
    from(s in "scopes", where: s.kind == "workspace" and s.scope_id == ^ws)
    |> Repo.update_all(set: [last_position: 2])

    accept_sub = Codec.encode_submission([{ObjectType.authorization_entry_v2(), accept_entry}])
    assert {:ok, [3]} = Scopes.submit(:workspace, ws, accept_sub, invitee.id)
  end
end
