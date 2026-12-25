defmodule Refmd.Sync.ScopesTest do
  # Scope servers are shared processes, so the database is shared too.
  use Refmd.DataCase, async: false

  import Ecto.Query

  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.{Codec, Memberships, ObjectType, Retention, Scopes, ScopeStore}

  require ObjectType

  @scenario "test/fixtures/sync_scenario.json"
  @zero_hash :binary.copy(<<0>>, 48)
  # Valid FIPS-203 ML-KEM-1024 public key encoding (all-zero polynomial coefficients < q = 3329).
  @valid_kem_pk <<1::16, 1568::16, 0::size(1568)-unit(8)>>

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})

    # Cached views of earlier tests refer to rolled-back data.
    for {_, pid, _, _} <- DynamicSupervisor.which_children(Refmd.Sync.ScopeSupervisor) do
      DynamicSupervisor.terminate_child(Refmd.Sync.ScopeSupervisor, pid)
    end

    scenario = @scenario |> File.read!() |> Jason.decode!()
    %{scenario: scenario}
  end

  defp decode(value), do: Base.decode64!(value)

  test "replays accounts, a workspace, members, keys, and content", %{scenario: scenario} do
    owner = decode(scenario["owner"])
    member = decode(scenario["member"])

    for step <- scenario["steps"] do
      kind = String.to_existing_atom(step["scope"])
      principal = if kind == :account, do: decode(step["id"]), else: owner
      result = Scopes.submit(kind, decode(step["id"]), decode(step["submission"]), principal)

      case step["expect"] do
        "ok" -> assert {:ok, [_ | _]} = result
        "existing" -> assert {:ok, [_]} = result
        "conflict" -> assert {:error, %{reason: :conflict, index: 0}} = result
      end
    end

    assert {:ok, _} = Scopes.view(:account, member)
  end

  test "answers a resubmission with the original positions", %{scenario: scenario} do
    [first | _] = scenario["steps"]
    id = decode(first["id"])
    submission = decode(first["submission"])
    assert {:ok, positions} = Scopes.submit(:account, id, submission, id)
    assert {:ok, ^positions} = Scopes.submit(:account, id, submission, id)
  end

  test "rejects malformed submissions" do
    id = :crypto.strong_rand_bytes(16)
    assert {:error, %{reason: :invalid}} = Scopes.submit(:account, id, <<1, 2, 3>>, id)

    unknown = Codec.encode_submission([{99, <<1>>}])
    assert {:error, %{reason: :invalid, index: 0}} = Scopes.submit(:account, id, unknown, id)
  end

  test "rebuilds a workspace view from stored objects", %{scenario: scenario} do
    for step <- Enum.take(scenario["steps"], 5) do
      kind = String.to_existing_atom(step["scope"])
      principal = if kind == :account, do: decode(step["id"]), else: decode(scenario["owner"])

      assert {:ok, _} =
               Scopes.submit(kind, decode(step["id"]), decode(step["submission"]), principal)
    end

    workspace = decode(scenario["workspace"])
    [{pid, _}] = Registry.lookup(Refmd.Sync.Registry, {:workspace, workspace})
    ref = Process.monitor(pid)
    Process.exit(pid, :kill)
    assert_receive {:DOWN, ^ref, :process, ^pid, _}

    assert {:ok, view} = Scopes.view(:workspace, workspace)
    state = Refmd.Protocol.federated_workspace_view_state(view)
    assert length(state.heads) == 1
    assert state.is_v2 == false
    assert length(state.members) == 2
  end

  test "wakes ScopeServer from scope_checkpoints after stop/:timeout, replays deltas, and advances content-only positions",
       %{scenario: scenario} do
    owner = decode(scenario["owner"])
    member = decode(scenario["member"])
    workspace = decode(scenario["workspace"])

    [owner_step, member_step, create_step, add_step, keys_step, content_step | _] =
      scenario["steps"]

    assert {:ok, _} = Scopes.submit(:account, owner, decode(owner_step["submission"]), owner)
    assert {:ok, _} = Scopes.submit(:account, member, decode(member_step["submission"]), member)

    assert {:ok, _} =
             Scopes.submit(:workspace, workspace, decode(create_step["submission"]), owner)

    # Stop ScopeServers cleanly -> terminate/2 flushes binary checkpoints.
    assert :ok = Scopes.stop(:workspace, workspace)
    assert :ok = Scopes.stop(:account, owner)
    assert Registry.lookup(Refmd.Sync.Registry, {:workspace, workspace}) == []

    cp_ws_1 = ScopeStore.load_checkpoint(:workspace, workspace)
    cp_acct = ScopeStore.load_checkpoint(:account, owner)
    assert cp_ws_1 != nil
    assert cp_ws_1.position == 1
    assert cp_ws_1.format_version == Protocol.checkpoint_format_version()
    assert cp_ws_1.account_ids == [owner]
    assert cp_acct != nil
    assert cp_acct.format_version == Protocol.checkpoint_format_version()

    # Simulate delta state objects arriving on another node while this ScopeServer
    # was stopped by storing `add_step` + `keys_step` and stopping again, then
    # rewinding `scope_checkpoints` back to `cp_ws_1` (position 1) to test delta catch-up.
    assert {:ok, _} = Scopes.submit(:workspace, workspace, decode(add_step["submission"]), owner)

    assert {:ok, [keys_pos]} =
             Scopes.submit(:workspace, workspace, decode(keys_step["submission"]), member)

    assert :ok = Scopes.stop(:workspace, workspace)

    from(c in "scope_checkpoints",
      where: c.scope_kind == "workspace" and c.scope_id == ^workspace
    )
    |> Repo.update_all(
      set: [
        position: cp_ws_1.position,
        account_ids: cp_ws_1.account_ids,
        bytes: cp_ws_1.bytes
      ]
    )

    # Cold wake restores checkpoint at pos 1, discovers member from delta auth entries,
    # replays positions 2..keys_pos, and persists the updated checkpoint immediately!
    assert {:ok, view} = Scopes.view(:workspace, workspace)
    state = Protocol.federated_workspace_view_state(view)
    assert length(state.members) == 2

    cp_ws_2 = ScopeStore.load_checkpoint(:workspace, workspace)
    assert cp_ws_2.position == keys_pos
    assert Enum.sort(cp_ws_2.account_ids) == Enum.sort([owner, member])

    # Admitting a content-only UpdateBatch does NOT re-serialize checkpoint bytes inline,
    # and idle :timeout performs a lightweight 8-byte position advance!
    bytes_before_content = cp_ws_2.bytes

    assert {:ok, [content_pos]} =
             Scopes.submit(:workspace, workspace, decode(content_step["submission"]), member)

    assert ScopeStore.load_checkpoint(:workspace, workspace).position == keys_pos

    [{ws_pid, _}] = Registry.lookup(Refmd.Sync.Registry, {:workspace, workspace})
    ref = Process.monitor(ws_pid)
    send(ws_pid, :timeout)
    assert_receive {:DOWN, ^ref, :process, ^ws_pid, :normal}

    cp_ws_3 = ScopeStore.load_checkpoint(:workspace, workspace)
    assert cp_ws_3.position == content_pos
    assert cp_ws_3.bytes == bytes_before_content
  end

  test "enforces device revocation occurring on :account while workspace ScopeServer is stopped immediately on cold wake" do
    owner = build_v2_account(1)
    member = build_v2_account(2)
    [member_dev_compromised, member_dev_clean] = member.devices

    assert {:ok, _} = Scopes.submit(:account, owner.id, owner.initial_submission, owner.id)
    assert {:ok, _} = Scopes.submit(:account, member.id, member.initial_submission, member.id)

    ws = :crypto.strong_rand_bytes(16)
    owner_dev = hd(owner.devices)
    {create_sub, h0, _wk0_id} = build_v2_create_workspace(ws, owner, owner_dev)
    assert {:ok, [1]} = Scopes.submit(:workspace, ws, create_sub, owner.id)

    {add_sub, h1} = build_v2_add_owner_member(ws, [h0], owner, owner_dev, member)
    assert {:ok, [2]} = Scopes.submit(:workspace, ws, add_sub, owner.id)

    # Stop the workspace ScopeServer so its checkpoint at position 2 holds member's
    # pre-revocation AccountLog (where member_dev_compromised was active).
    assert :ok = Scopes.stop(:workspace, ws)
    assert Registry.lookup(Refmd.Sync.Registry, {:workspace, ws}) == []
    assert ScopeStore.load_checkpoint(:workspace, ws).position == 2

    # WHILE the workspace ScopeServer is stopped, member rotates authority and
    # revokes `member_dev_compromised` on their `:account` scope!
    {revocation_sub, member_after_revoke} =
      build_account_full_device_revocation(member, member_dev_compromised)

    assert {:ok, _} = Scopes.submit(:account, member.id, revocation_sub, member.id)

    # Stop `:account` too so BOTH `:account` and `:workspace` wake cold from checkpoints!
    assert :ok = Scopes.stop(:account, member.id)
    assert Registry.lookup(Refmd.Sync.Registry, {:account, member.id}) == []

    # 1. Forged DeleteWorkspace signed by the revoked device is rejected IMMEDIATELY
    #    on cold workspace checkpoint wake!
    forged_sub =
      build_v2_delete_workspace(
        ws,
        [h1],
        member_after_revoke,
        member_dev_compromised
      )

    assert {:error, %{reason: :forbidden, index: 0}} =
             Scopes.submit(:workspace, ws, forged_sub, member.id)

    # 2. The woken workspace state reflects `needs_key_replacement: true` immediately!
    assert {:ok, view} = Scopes.view(:workspace, ws)
    ws_state = Protocol.federated_workspace_view_state(view)
    assert ws_state.deleted == false
    assert ws_state.needs_key_replacement == true

    # 3. Clean non-revoked device of member remains authorized!
    clean_delete_sub =
      build_v2_delete_workspace(
        ws,
        [h1],
        member_after_revoke,
        member_dev_clean
      )

    assert {:ok, [3]} = Scopes.submit(:workspace, ws, clean_delete_sub, member.id)
    assert {:ok, view_after} = Scopes.view(:workspace, ws)
    assert Protocol.federated_workspace_view_state(view_after).deleted == true
  end

  test "gracefully falls back to full replay and repairs corrupt, wrong-version, wrong-id, and ahead-of-DB checkpoints",
       %{scenario: scenario} do
    owner = decode(scenario["owner"])
    workspace = decode(scenario["workspace"])

    for step <- Enum.take(scenario["steps"], 5) do
      kind = String.to_existing_atom(step["scope"])
      principal = if kind == :account, do: decode(step["id"]), else: owner

      assert {:ok, _} =
               Scopes.submit(kind, decode(step["id"]), decode(step["submission"]), principal)
    end

    assert :ok = Scopes.stop(:workspace, workspace)
    assert :ok = Scopes.stop(:account, owner)
    good_cp = ScopeStore.load_checkpoint(:workspace, workspace)
    assert good_cp != nil
    last_pos = good_cp.position

    corruptions = [
      [bytes: <<"corrupt-garbage-payload">>],
      [format_version: 999],
      [bytes: ScopeStore.load_checkpoint(:account, owner).bytes],
      [position: last_pos + 500]
    ]

    for overrides <- corruptions do
      from(c in "scope_checkpoints",
        where: c.scope_kind == "workspace" and c.scope_id == ^workspace
      )
      |> Repo.update_all(set: overrides)

      assert {:ok, view} = Scopes.view(:workspace, workspace)
      state = Protocol.federated_workspace_view_state(view)
      assert length(state.members) == 2

      repaired = ScopeStore.load_checkpoint(:workspace, workspace)
      assert repaired.position == last_pos
      assert repaired.format_version == Protocol.checkpoint_format_version()

      assert {:ok, _} =
               Protocol.federated_workspace_view_from_checkpoint(workspace, repaired.bytes, [])

      assert :ok = Scopes.stop(:workspace, workspace)
    end
  end

  test "Retention purge_workspace and cleanup_account_scope clean up scope_checkpoints",
       %{scenario: scenario} do
    owner = decode(scenario["owner"])
    member = decode(scenario["member"])
    workspace = decode(scenario["workspace"])
    [owner_step, member_step, create_step | _] = scenario["steps"]

    # `owner` is referenced by `workspace`; `member` has not been added to `workspace`
    # yet so `member` is an unreferenced account scope with a recovery_backup!
    assert {:ok, _} = Scopes.submit(:account, owner, decode(owner_step["submission"]), owner)
    assert {:ok, _} = Scopes.submit(:account, member, decode(member_step["submission"]), member)

    assert {:ok, _} =
             Scopes.submit(:workspace, workspace, decode(create_step["submission"]), owner)

    assert :ok = Scopes.stop(:account, owner)
    assert :ok = Scopes.stop(:account, member)
    assert :ok = Scopes.stop(:workspace, workspace)

    assert ScopeStore.load_checkpoint(:account, owner) != nil
    assert ScopeStore.load_checkpoint(:account, member) != nil
    assert ScopeStore.load_checkpoint(:workspace, workspace) != nil

    # Re-warm `:account` for `owner` before cleanup_account_scope to verify that
    # stopping the running ScopeServer does NOT re-flush a stale backup_sequence checkpoint!
    assert {:ok, _} = Scopes.view(:account, owner)
    assert :ok = Retention.Cleanup.cleanup_account_scope(owner)
    assert ScopeStore.load_checkpoint(:account, owner) == nil
    assert Registry.lookup(Refmd.Sync.Registry, {:account, owner}) == []

    # Waking `owner` after recovery_backup cleanup rebuilds cleanly from retained account_records.
    assert {:ok, rebuilt_owner_view} = Scopes.view(:account, owner)
    assert Protocol.account_view_fingerprint(rebuilt_owner_view) != nil
    assert ScopeStore.load_checkpoint(:account, owner) != nil

    # Unreferenced `member` account scope is deleted along with its checkpoint via CASCADE.
    assert :ok = Retention.Cleanup.cleanup_account_scope(member)
    assert ScopeStore.load_checkpoint(:account, member) == nil

    # Re-warm `workspace` and purge it: scope row + checkpoint row are gone and stay gone.
    assert {:ok, _} = Scopes.view(:workspace, workspace)
    assert :ok = Retention.Cleanup.purge_workspace(workspace)
    assert ScopeStore.load_checkpoint(:workspace, workspace) == nil
    assert Registry.lookup(Refmd.Sync.Registry, {:workspace, workspace}) == []
  end

  test "cold ScopeServer wake with 16,000 ResourceKeysV2 objects completes in < 50 ms from checkpoint vs > 1,000 ms un-checkpointed" do
    owner = build_v2_account(1)
    owner_dev = hd(owner.devices)
    assert {:ok, _} = Scopes.submit(:account, owner.id, owner.initial_submission, owner.id)

    ws = :crypto.strong_rand_bytes(16)
    {create_sub, h0, wk0_id} = build_v2_create_workspace(ws, owner, owner_dev)
    assert {:ok, [1]} = Scopes.submit(:workspace, ws, create_sub, owner.id)

    total_rk = 16_000
    rk_objects = build_v2_resource_key_objects(ws, wk0_id, [h0], owner, owner_dev, total_rk)

    rk_objects
    |> Enum.chunk_every(500)
    |> Enum.each(fn batch ->
      assert {:ok, positions} =
               Scopes.submit(:workspace, ws, Codec.encode_submission(batch), owner.id)

      assert length(positions) == 500
    end)

    # Inline checkpointing already persisted during the state admissions.
    assert ScopeStore.load_checkpoint(:workspace, ws).position >= total_rk

    # 1. Measure cold UN-CHECKPOINTED replay across 12,001 ML-DSA-87 signed state objects.
    assert :ok = Scopes.stop(:workspace, ws)
    assert :ok = Scopes.stop(:account, owner.id)
    assert :ok = ScopeStore.delete_checkpoint(:workspace, ws)
    assert ScopeStore.load_checkpoint(:workspace, ws) == nil

    t0_uncheckpointed = System.monotonic_time(:microsecond)
    assert Memberships.list(owner.id) == [ws]
    assert {:ok, view_cold} = Scopes.view(:workspace, ws)
    uncheckpointed_ms = (System.monotonic_time(:microsecond) - t0_uncheckpointed) / 1_000.0

    assert Protocol.federated_workspace_view_state(view_cold).is_v2 == true
    assert ScopeStore.load_checkpoint(:workspace, ws).position == total_rk + 1

    assert uncheckpointed_ms > 1_000.0,
           "expected un-checkpointed #{total_rk + 1}-signature ML-DSA-87 replay to exceed 1,000 ms, got #{Float.round(uncheckpointed_ms, 2)} ms"

    # 2. Stop BOTH `:workspace` and `:account` ScopeServers and measure cold CHECKPOINTED wake.
    assert :ok = Scopes.stop(:workspace, ws)
    assert :ok = Scopes.stop(:account, owner.id)
    assert Registry.lookup(Refmd.Sync.Registry, {:workspace, ws}) == []
    assert Registry.lookup(Refmd.Sync.Registry, {:account, owner.id}) == []

    t0_checkpointed = System.monotonic_time(:microsecond)
    assert Memberships.list(owner.id) == [ws]
    assert {:ok, view_fast} = Scopes.view(:workspace, ws)
    checkpointed_ms = (System.monotonic_time(:microsecond) - t0_checkpointed) / 1_000.0

    state_fast = Protocol.federated_workspace_view_state(view_fast)
    assert state_fast.is_v2 == true
    assert state_fast.heads == [h0]

    assert checkpointed_ms < 50.0,
           "expected cold checkpoint wake to finish in < 50 ms, got #{Float.round(checkpointed_ms, 2)} ms (un-checkpointed was #{Float.round(uncheckpointed_ms, 2)} ms)"

    assert uncheckpointed_ms / max(checkpointed_ms, 0.01) > 25.0

    # Verify the restored ResourceKeyDags remain live for subsequent duplicate-root checks:
    # re-submitting a forged root ResourceKeysV2 for resource #12,000 is rejected!
    [last_rk_obj] =
      build_v2_resource_key_objects(ws, wk0_id, [h0], owner, owner_dev, 1, total_rk, 99)

    assert {:error, %{reason: :invalid, index: 0}} =
             Scopes.submit(:workspace, ws, Codec.encode_submission([last_rk_obj]), owner.id)
  end

  test "rolled-back DB transactions and abnormal GenServer crashes never poison :account or :workspace checkpoints",
       %{scenario: scenario} do
    # --- Part A: `:account` rolled-back transaction after `evaluate/3` interior mutation ---
    acct = build_v2_account(1)
    assert {:ok, [1, 2]} = Scopes.submit(:account, acct.id, acct.initial_submission, acct.id)
    assert :ok = Scopes.stop(:account, acct.id)
    assert ScopeStore.load_checkpoint(:account, acct.id).position == 2

    # Warm `:account` view at position 2.
    assert {:ok, _} = Scopes.view(:account, acct.id)

    {rev_sub, _} = build_account_full_device_revocation(acct, hd(acct.devices))

    # Pre-insert an orphan conflicting row at position 3 (while `scopes.last_position`
    # remains 2) so `evaluate/3` mutates `AccountView` in place and `ScopeStore.insert`
    # raises `Postgrex.Error` (unique_violation), rolling back the transaction!
    now = DateTime.utc_now()

    Repo.insert_all("objects", [
      %{
        scope_kind: "account",
        scope_id: acct.id,
        position: 3,
        object_type: ObjectType.account_record(),
        bytes: <<"orphan">>,
        digest: :crypto.hash(:sha384, "orphan-account-3"),
        stored_at: now
      }
    ])

    assert {:error, %{reason: :duplicate}} =
             Scopes.submit(:account, acct.id, rev_sub, acct.id)

    # Clean stop (`terminate(:shutdown, state)`) must NOT flush the rolled-back AccountLog!
    assert :ok = Scopes.stop(:account, acct.id)

    from(o in "objects",
      where: o.scope_kind == "account" and o.scope_id == ^acct.id and o.position == 3
    )
    |> Repo.delete_all()

    # Cold wake from `scope_checkpoints` must accept `rev_sub` cleanly without `:conflict`!
    assert {:ok, [3, 4]} = Scopes.submit(:account, acct.id, rev_sub, acct.id)

    # --- Part B: `:workspace` rolled-back transaction after `evaluate/3` interior mutation ---
    owner = build_v2_account(1)
    member = build_v2_account(1)
    owner_dev = hd(owner.devices)
    assert {:ok, _} = Scopes.submit(:account, owner.id, owner.initial_submission, owner.id)
    assert {:ok, _} = Scopes.submit(:account, member.id, member.initial_submission, member.id)

    ws = :crypto.strong_rand_bytes(16)
    {create_sub, h0, _wk0_id} = build_v2_create_workspace(ws, owner, owner_dev)
    assert {:ok, [1]} = Scopes.submit(:workspace, ws, create_sub, owner.id)
    assert :ok = Scopes.stop(:workspace, ws)
    assert {:ok, _} = Scopes.view(:workspace, ws)

    {add_sub, _h1} = build_v2_add_owner_member(ws, [h0], owner, owner_dev, member)

    Repo.insert_all("objects", [
      %{
        scope_kind: "workspace",
        scope_id: ws,
        position: 2,
        object_type: ObjectType.authorization_entry_v2(),
        bytes: <<"orphan-ws">>,
        digest: :crypto.hash(:sha384, "orphan-ws-2"),
        stored_at: now
      }
    ])

    assert {:error, %{reason: :duplicate}} =
             Scopes.submit(:workspace, ws, add_sub, owner.id)

    assert :ok = Scopes.stop(:workspace, ws)

    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^ws and o.position == 2
    )
    |> Repo.delete_all()

    assert {:ok, ws_view_after_rollback} = Scopes.view(:workspace, ws)
    assert length(Protocol.federated_workspace_view_state(ws_view_after_rollback).members) == 1
    assert {:ok, [2]} = Scopes.submit(:workspace, ws, add_sub, owner.id)
    assert :ok = Scopes.stop(:workspace, ws)

    # --- Part C: Abnormal GenServer crash mid-transaction after interior NIF mutation ---
    acct2 = build_v2_account(1)
    assert {:ok, [1, 2]} = Scopes.submit(:account, acct2.id, acct2.initial_submission, acct2.id)
    assert :ok = Scopes.stop(:account, acct2.id)
    assert {:ok, live_acct_view} = Scopes.view(:account, acct2.id)

    {rev_sub2, _} = build_account_full_device_revocation(acct2, hd(acct2.devices))
    # Mutate the live NIF AccountView resource in place (as `evaluate/3` does before DB commit),
    # mark dirty_state_count > 0, and crash the GenServer with an uncaught exception!
    assert {:ok, _} = Protocol.account_view_apply(live_acct_view, rev_sub2)
    [{acct2_pid, _}] = Registry.lookup(Refmd.Sync.Registry, {:account, acct2.id})
    :sys.replace_state(acct2_pid, &%{&1 | dirty_state_count: 1})

    acct2_ref = Process.monitor(acct2_pid)

    ExUnit.CaptureLog.capture_log(fn ->
      catch_exit(GenServer.call(acct2_pid, :simulate_mid_tx_crash))
      assert_receive {:DOWN, ^acct2_ref, :process, ^acct2_pid, {:function_clause, _}}
    end)

    # Abnormal `terminate/2` must NOT have flushed the uncommitted NIF view!
    assert {:ok, [3, 4]} = Scopes.submit(:account, acct2.id, rev_sub2, acct2.id)

    # Same abnormal crash check on `:workspace`:
    ws2 = :crypto.strong_rand_bytes(16)
    {create_sub2, h0_2, _} = build_v2_create_workspace(ws2, owner, owner_dev)
    assert {:ok, [1]} = Scopes.submit(:workspace, ws2, create_sub2, owner.id)
    assert :ok = Scopes.stop(:workspace, ws2)
    assert {:ok, live_ws2_view} = Scopes.view(:workspace, ws2)

    {add_sub2, _} = build_v2_add_owner_member(ws2, [h0_2], owner, owner_dev, member)

    assert {:ok, _} =
             Protocol.federated_workspace_view_apply_with_accounts(
               live_ws2_view,
               add_sub2,
               [elem(Scopes.view(:account, member.id), 1)]
             )

    [{ws2_pid, _}] = Registry.lookup(Refmd.Sync.Registry, {:workspace, ws2})
    :sys.replace_state(ws2_pid, &%{&1 | dirty_state_count: 1})

    ws2_ref = Process.monitor(ws2_pid)

    ExUnit.CaptureLog.capture_log(fn ->
      catch_exit(GenServer.call(ws2_pid, :simulate_mid_tx_ws_crash))
      assert_receive {:DOWN, ^ws2_ref, :process, ^ws2_pid, {:function_clause, _}}
    end)

    assert {:ok, ws2_woke} = Scopes.view(:workspace, ws2)
    assert length(Protocol.federated_workspace_view_state(ws2_woke).members) == 1

    # --- Part D: Externally rewound checkpoint is rewritten (not blindly advanced) on content flush,
    #             corrupt fallback avoids duplicate PubSub subscriptions, and empty mldsa87_sign_batch validates seed ---
    assert {:error, :invalid} =
             Protocol.mldsa87_sign_batch(<<1, 2, 3>>, "refmd.v2.resource-key", [])

    assert {:ok, []} =
             Protocol.mldsa87_sign_batch(:binary.copy(<<7>>, 32), "refmd.v2.resource-key", [])

    sc_owner = decode(scenario["owner"])
    sc_member = decode(scenario["member"])
    sc_ws = decode(scenario["workspace"])
    [o_step, m_step, c_step, a_step, k_step, u_step | _] = scenario["steps"]

    assert {:ok, _} = Scopes.submit(:account, sc_owner, decode(o_step["submission"]), sc_owner)
    assert {:ok, _} = Scopes.submit(:account, sc_member, decode(m_step["submission"]), sc_member)
    assert {:ok, _} = Scopes.submit(:workspace, sc_ws, decode(c_step["submission"]), sc_owner)
    assert :ok = Scopes.stop(:workspace, sc_ws)
    cp_at_1 = ScopeStore.load_checkpoint(:workspace, sc_ws)

    assert {:ok, _} = Scopes.submit(:workspace, sc_ws, decode(a_step["submission"]), sc_owner)

    assert {:ok, [k_pos]} =
             Scopes.submit(:workspace, sc_ws, decode(k_step["submission"]), sc_member)

    assert :ok = Scopes.stop(:workspace, sc_ws)
    assert ScopeStore.load_checkpoint(:workspace, sc_ws).position == k_pos

    # Warm at `k_pos` (`checkpoint_position == k_pos`), then externally rewind DB checkpoint to pos 1!
    assert {:ok, _} = Scopes.view(:workspace, sc_ws)

    from(c in "scope_checkpoints", where: c.scope_kind == "workspace" and c.scope_id == ^sc_ws)
    |> Repo.update_all(
      set: [
        position: cp_at_1.position,
        account_ids: cp_at_1.account_ids,
        bytes: cp_at_1.bytes
      ]
    )

    # Admit content-only UpdateBatch (`dirty_state_count == 0`) and stop cleanly:
    # `min_position` guard detects rewound row and rewrites full checkpoint bytes!
    assert {:ok, [u_pos]} =
             Scopes.submit(:workspace, sc_ws, decode(u_step["submission"]), sc_member)

    assert :ok = Scopes.stop(:workspace, sc_ws)

    rewritten_cp = ScopeStore.load_checkpoint(:workspace, sc_ws)
    assert rewritten_cp.position == u_pos
    assert rewritten_cp.bytes != cp_at_1.bytes
    assert {:ok, woke_after_rewrite} = Scopes.view(:workspace, sc_ws)
    assert length(Protocol.federated_workspace_view_state(woke_after_rewrite).members) == 2

    # Corrupt checkpoint fallback does not register duplicate PubSub subscriptions for the same pid.
    assert :ok = Scopes.stop(:workspace, sc_ws)

    from(c in "scope_checkpoints", where: c.scope_kind == "workspace" and c.scope_id == ^sc_ws)
    |> Repo.update_all(set: [bytes: <<"corrupt">>])

    assert {:ok, _} = Scopes.view(:workspace, sc_ws)
    [{sc_ws_pid, _}] = Registry.lookup(Refmd.Sync.Registry, {:workspace, sc_ws})
    topic = Refmd.Sync.Events.account_log_topic(sc_owner)

    pids_on_topic =
      for {pid, _} <- Registry.lookup(Refmd.PubSub, topic), pid == sc_ws_pid, do: pid

    assert length(pids_on_topic) == 1
  end

  # ---- Pure-Elixir Wire Builders for Cryptographically Valid v2 Protocol Fixtures ----

  defp labeled_hash(label, context) do
    labeled = <<
      byte_size(label)::8,
      label::binary,
      byte_size(context)::32,
      context::binary
    >>

    :crypto.hash(:sha384, labeled)
  end

  defp sign_one!(seed, label, tbs) do
    {:ok, [sig]} = Protocol.mldsa87_sign_batch(seed, label, [tbs])
    <<tbs::binary, sig::binary>>
  end

  defp build_v2_account(device_count) when device_count >= 1 do
    account_id = :crypto.strong_rand_bytes(16)
    {:ok, id_seed, id_pk} = Protocol.s2s_generate_signing_key()
    {:ok, cert_seed, cert_pk} = Protocol.s2s_generate_signing_key()
    fingerprint = labeled_hash("refmd.v1.account-fingerprint", id_pk)

    auth_tbs = <<
      1::16,
      account_id::binary-size(16),
      0::64,
      @zero_hash::binary,
      1_000::64,
      1::16,
      0::32,
      id_pk::binary,
      cert_pk::binary
    >>

    auth_rec = sign_one!(id_seed, "refmd.v1.authority-record", auth_tbs)
    h0 = labeled_hash("refmd.v1.account-record-hash", auth_rec)

    {dev_records, devices, last_seq, last_hash} =
      Enum.reduce(1..device_count, {[], [], 0, h0}, fn idx, {recs, devs, prev_seq, prev_hash} ->
        seq = prev_seq + 1
        dev_id = :crypto.strong_rand_bytes(16)
        {:ok, dev_seed, dev_pk} = Protocol.s2s_generate_signing_key()

        dev_tbs = <<
          1::16,
          account_id::binary-size(16),
          seq::64,
          prev_hash::binary-size(48),
          1_000 + idx::64,
          2::16,
          dev_id::binary-size(16),
          dev_pk::binary,
          @valid_kem_pk::binary,
          1::16,
          0::8
        >>

        dev_rec = sign_one!(cert_seed, "refmd.v1.device-certificate", dev_tbs)
        dev_hash = labeled_hash("refmd.v1.account-record-hash", dev_rec)
        dev = %{id: dev_id, seed: dev_seed, pk: dev_pk, certificate: dev_hash}
        {recs ++ [dev_rec], devs ++ [dev], seq, dev_hash}
      end)

    records = [auth_rec | dev_records]

    submission =
      records
      |> Enum.map(&{ObjectType.account_record(), &1})
      |> Codec.encode_submission()

    %{
      id: account_id,
      id_seed: id_seed,
      id_pk: id_pk,
      cert_seed: cert_seed,
      cert_pk: cert_pk,
      authority_generation: 0,
      fingerprint: fingerprint,
      sequence: last_seq,
      last_hash: last_hash,
      devices: devices,
      initial_submission: submission
    }
  end

  defp build_account_full_device_revocation(account, revoked_dev) do
    {:ok, new_cert_seed, new_cert_pk} = Protocol.s2s_generate_signing_key()
    next_gen = account.authority_generation + 1
    seq1 = account.sequence + 1

    rot_tbs = <<
      1::16,
      account.id::binary-size(16),
      seq1::64,
      account.last_hash::binary-size(48),
      5_000::64,
      1::16,
      next_gen::32,
      account.id_pk::binary,
      new_cert_pk::binary
    >>

    rot_rec = sign_one!(account.id_seed, "refmd.v1.authority-record", rot_tbs)
    rot_hash = labeled_hash("refmd.v1.account-record-hash", rot_rec)

    seq2 = seq1 + 1

    rev_tbs = <<
      1::16,
      account.id::binary-size(16),
      seq2::64,
      rot_hash::binary-size(48),
      5_001::64,
      3::16,
      revoked_dev.id::binary-size(16),
      revoked_dev.certificate::binary-size(48)
    >>

    rev_rec = sign_one!(new_cert_seed, "refmd.v1.device-revocation", rev_tbs)
    rev_hash = labeled_hash("refmd.v1.account-record-hash", rev_rec)

    sub =
      Codec.encode_submission([
        {ObjectType.account_record(), rot_rec},
        {ObjectType.account_record(), rev_rec}
      ])

    updated = %{
      account
      | cert_seed: new_cert_seed,
        cert_pk: new_cert_pk,
        authority_generation: next_gen,
        sequence: seq2,
        last_hash: rev_hash
    }

    {sub, updated}
  end

  defp dummy_aead_ciphertext(sender_cert) do
    <<
      1::16,
      sender_cert::binary-size(48),
      0::32,
      12::8,
      0::96,
      16::32,
      0::128
    >>
  end

  defp encode_hash_vec(hashes) do
    sorted = hashes |> Enum.uniq() |> Enum.sort()
    body = IO.iodata_to_binary(sorted)
    <<byte_size(body)::16, body::binary>>
  end

  defp build_v2_create_workspace(ws, owner, owner_dev) do
    wk0 = :binary.copy(<<0x42>>, 32)

    wk_id_input = <<
      ws::binary-size(16),
      0::16,
      0::16,
      owner_dev.certificate::binary-size(48),
      wk0::binary-size(32)
    >>

    wk0_id = labeled_hash("refmd.v2.workspace-key-id", wk_id_input)

    private_settings =
      <<wk0_id::binary-size(48), dummy_aead_ciphertext(owner_dev.certificate)::binary>>

    tbs = <<
      2::16,
      ws::binary-size(16),
      0::16,
      0::16,
      1_000::64,
      owner.id::binary-size(16),
      owner_dev.certificate::binary-size(48),
      owner.sequence::64,
      1::16,
      owner.fingerprint::binary-size(48),
      0::16,
      30::32,
      90::32,
      private_settings::binary,
      wk0_id::binary-size(48)
    >>

    entry = sign_one!(owner_dev.seed, "refmd.v2.authorization-entry", tbs)
    entry_hash = labeled_hash("refmd.v2.authorization-entry-hash", entry)
    sub = Codec.encode_submission([{ObjectType.authorization_entry_v2(), entry}])
    {sub, entry_hash, wk0_id}
  end

  defp build_v2_add_owner_member(ws, parents, author, author_dev, target_member) do
    parents_vec = encode_hash_vec(parents)
    owner_role = :binary.copy(<<0>>, 16)

    tbs = <<
      2::16,
      ws::binary-size(16),
      parents_vec::binary,
      parents_vec::binary,
      2_000::64,
      author.id::binary-size(16),
      author_dev.certificate::binary-size(48),
      author.sequence::64,
      2::16,
      target_member.id::binary-size(16),
      target_member.fingerprint::binary-size(48),
      owner_role::binary-size(16),
      0::8,
      0::8
    >>

    entry = sign_one!(author_dev.seed, "refmd.v2.authorization-entry", tbs)
    entry_hash = labeled_hash("refmd.v2.authorization-entry-hash", entry)
    sub = Codec.encode_submission([{ObjectType.authorization_entry_v2(), entry}])
    {sub, entry_hash}
  end

  defp build_v2_delete_workspace(ws, parents, author, author_dev) do
    parents_vec = encode_hash_vec(parents)

    tbs = <<
      2::16,
      ws::binary-size(16),
      parents_vec::binary,
      parents_vec::binary,
      9_000::64,
      author.id::binary-size(16),
      author_dev.certificate::binary-size(48),
      author.sequence::64,
      14::16
    >>

    entry = sign_one!(author_dev.seed, "refmd.v2.authorization-entry", tbs)
    Codec.encode_submission([{ObjectType.authorization_entry_v2(), entry}])
  end

  defp build_v2_resource_key_objects(
         ws,
         wk_id,
         auth_heads,
         author,
         author_dev,
         count,
         start_index \\ 1,
         salt_byte \\ 0x55
       ) do
    signer_v2 = <<
      author_dev.certificate::binary-size(48),
      author.sequence::64,
      encode_hash_vec(auth_heads)::binary
    >>

    wrapped_ct = dummy_aead_ciphertext(author_dev.certificate)

    items_and_tbs =
      for idx <- start_index..(start_index + count - 1) do
        resource_id = <<idx::64, 0xA1B2C3D4E5F60718::64>>
        rk_secret = :crypto.hash(:sha256, <<salt_byte::8, idx::64>>)

        rk_id_input = <<
          ws::binary-size(16),
          resource_id::binary-size(16),
          wk_id::binary-size(48),
          0::16,
          author_dev.certificate::binary-size(48),
          rk_secret::binary-size(32)
        >>

        key_id = labeled_hash("refmd.v2.resource-key-id", rk_id_input)

        encoded_item = <<
          resource_id::binary-size(16),
          key_id::binary-size(48),
          0::16,
          wrapped_ct::binary,
          0::16
        >>

        leaf = labeled_hash("refmd.v2.resource-key-leaf", encoded_item)

        batch_tbs = <<
          ws::binary-size(16),
          wk_id::binary-size(48),
          signer_v2::binary,
          1::32,
          leaf::binary-size(48)
        >>

        {encoded_item, batch_tbs}
      end

    tbs_list = Enum.map(items_and_tbs, &elem(&1, 1))
    {:ok, sigs} = Protocol.mldsa87_sign_batch(author_dev.seed, "refmd.v2.resource-key", tbs_list)

    Enum.zip(items_and_tbs, sigs)
    |> Enum.map(fn {{encoded_item, batch_tbs}, sig} ->
      bytes = <<
        batch_tbs::binary,
        sig::binary,
        byte_size(encoded_item)::32,
        encoded_item::binary
      >>

      {ObjectType.resource_keys_v2(), bytes}
    end)
  end
end
