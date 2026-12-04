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
end
