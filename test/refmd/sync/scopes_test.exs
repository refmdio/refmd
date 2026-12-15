defmodule Refmd.Sync.ScopesTest do
  # Scope servers are shared processes, so the database is shared too.
  use Refmd.DataCase, async: false

  alias Refmd.Sync.{Codec, Scopes}

  @scenario "test/fixtures/sync_scenario.json"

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
end
