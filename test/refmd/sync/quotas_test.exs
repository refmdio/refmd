defmodule Refmd.Sync.QuotasTest do
  use Refmd.DataCase, async: false

  alias Refmd.Sync.{Quotas, Scopes}

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})

    for {_, pid, _, _} <- DynamicSupervisor.which_children(Refmd.Sync.ScopeSupervisor) do
      DynamicSupervisor.terminate_child(Refmd.Sync.ScopeSupervisor, pid)
    end

    previous = Application.get_env(:refmd, Quotas)
    on_exit(fn -> Application.put_env(:refmd, Quotas, previous || []) end)
    %{scenario: "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()}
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
end
