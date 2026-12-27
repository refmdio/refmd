defmodule Refmd.Sync.ObjectsTest do
  use Refmd.DataCase, async: false

  alias Refmd.{Accounts, AccountsFixtures, ScenarioFixtures}
  alias Refmd.Sync.{ObjectType, Objects}

  require ObjectType

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})
    ScenarioFixtures.reset_scope_servers()
    on_exit(fn -> ScenarioFixtures.reset_scope_servers() end)
    %{scenario: ScenarioFixtures.sync_scenario()}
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

    now = DateTime.utc_now()
    assert Objects.to_unix_ms(now) == DateTime.to_unix(now, :millisecond)
    assert Objects.to_unix_ms(DateTime.to_naive(now)) == DateTime.to_unix(now, :millisecond)
    assert Objects.to_unix_ms(123_456) == 123_456

    assert Objects.workspace_principal?(workspace, owner)
    assert Objects.workspace_principal?(workspace, member)
    assert owner in Objects.workspace_principals(workspace)
    assert workspace in Objects.account_workspaces(owner)
    assert Objects.account_record_count(owner) > 0
    assert Objects.account_records(owner, 0) != []
    assert Objects.account_records(owner, 100) == []
    assert is_binary(Objects.account_log_batch(owner))

    {page1, complete1} = Objects.resource_page(workspace, owner, resource, 0, 100, 1)
    assert length(page1) == 1
    refute complete1

    {all_res, complete_all} =
      Objects.resource_page(workspace, owner, resource, 0, 100, 4 * 1024 * 1024)

    assert length(all_res) >= 1
    assert complete_all

    assert {[], true} =
             Objects.resource_page(
               workspace,
               owner,
               :crypto.strong_rand_bytes(16),
               0,
               100,
               1024
             )

    assert Objects.load_bytes([]) == []
    meta = Objects.metadata_page(:workspace, workspace, 0, 2)
    assert length(meta) == 2
    loaded = Objects.load_bytes(meta)
    assert Enum.all?(loaded, &is_binary(&1.bytes))

    page1 = Objects.workspace_export_page(workspace, 0, 1)
    assert length(page1) == 2
    [{first_pos, _, _}, {second_pos, _, _}] = page1
    assert second_pos > first_pos
    page2 = Objects.workspace_export_page(workspace, first_pos, 1)
    assert hd(page2) |> elem(0) == second_pos

    auth_entries = Objects.workspace_auth_entries(workspace)
    assert length(auth_entries) >= 2
    {_pos, _stored, _type, first_bytes, _accts} = hd(auth_entries)
    {:ok, %{entry_hash: h1}} = Refmd.Protocol.authorization_entry_v1_info(first_bytes)
    by_hash = Objects.workspace_entries_by_hashes(workspace, [h1])
    assert Map.has_key?(by_hash, h1)

    refute Objects.entry_hash_exists?(workspace, :binary.copy(<<0>>, 48))
    assert is_list(Objects.workspace_manifest_objects(workspace))
  end

  test "batch account_record_counts/1, accounts_records_map/1, account_log_batches/1, and local_account_ids/1 match single-account queries",
       %{scenario: scenario} do
    %{owner: owner, member: member} = bootstrap_workspace(scenario, [0, 1, 2, 3])
    missing = :crypto.strong_rand_bytes(16)

    assert Objects.account_record_counts([]) == %{}
    assert Objects.account_record_counts([nil, "short"]) == %{}
    assert Objects.accounts_records_map([]) == %{}
    assert Objects.accounts_records_map([nil, "short"]) == %{}
    assert Objects.account_log_batches([]) == %{}
    assert Objects.workspace_entries_by_hashes(:crypto.strong_rand_bytes(16), []) == %{}
    assert Accounts.local_account_ids([]) == MapSet.new()

    counts = Objects.account_record_counts([owner, member, missing, "short"])
    assert counts[owner] == Objects.account_record_count(owner)
    assert counts[member] == Objects.account_record_count(member)
    assert Map.get(counts, missing, 0) == 0

    records_map = Objects.accounts_records_map([owner, member, missing])
    assert records_map[owner] == Objects.account_records(owner, 0)
    assert records_map[member] == Objects.account_records(member, 0)
    assert records_map[missing] == []

    batches = Objects.account_log_batches([owner, member, missing])
    assert batches[owner] == Objects.account_log_batch(owner)
    assert batches[member] == Objects.account_log_batch(member)
    assert batches[missing] == Objects.account_log_batch(missing)

    _owner_user = AccountsFixtures.bound_user_fixture(owner)
    local_set = Accounts.local_account_ids([owner, member, "short"])
    assert MapSet.equal?(local_set, MapSet.new([owner]))
  end
end
