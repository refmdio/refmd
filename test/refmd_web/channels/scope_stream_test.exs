defmodule RefmdWeb.ScopeStreamTest do
  use Refmd.DataCase, async: false

  alias Refmd.{ScenarioFixtures, V2Fixtures}
  alias Refmd.Sync.{ObjectType, Scopes}
  alias RefmdWeb.ScopeStream

  require ObjectType

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})
    ScenarioFixtures.reset_scope_servers()
    on_exit(fn -> ScenarioFixtures.reset_scope_servers() end)
    :ok
  end

  defp test_socket(transport_pid, assigns) do
    %Phoenix.Socket{
      joined: true,
      transport_pid: transport_pid,
      serializer: Phoenix.ChannelTest.NoopSerializer,
      topic: "workspace:test",
      channel: RefmdWeb.WorkspaceChannel,
      join_ref: "1",
      ref: "2",
      assigns: assigns
    }
  end

  test "validates after_position/1 cursor bounds and client_dag_v2?/1 capability lists" do
    assert ScopeStream.after_position(%{"after" => 0}) == 0
    assert ScopeStream.after_position(%{"after" => 42}) == 42
    assert ScopeStream.after_position(%{"after" => -1}) == 0
    assert ScopeStream.after_position(%{"after" => "10"}) == 0
    assert ScopeStream.after_position(%{}) == 0

    assert ScopeStream.client_dag_v2?(%{"capabilities" => ["dag_v2"]})
    refute ScopeStream.client_dag_v2?(%{"capabilities" => ["v1"]})
    refute ScopeStream.client_dag_v2?(%{"capabilities" => "dag_v2"})
    refute ScopeStream.client_dag_v2?(%{})
  end

  test "pauses catch_up at > 32 queued transport messages, handles dead transport_pid, and pushes upgrade_required to v1 clients on v2 scopes" do
    owner = V2Fixtures.build_account(1)
    [owner_dev] = owner.devices
    assert {:ok, _} = Scopes.submit(:account, owner.id, owner.initial_submission, owner.id)

    ws = :crypto.strong_rand_bytes(16)
    {create_sub, _head_hash, _wk_id} = V2Fixtures.build_create_workspace(ws, owner, owner_dev)
    assert {:ok, [1]} = Scopes.submit(:workspace, ws, create_sub, owner.id)

    # Spawn a transport process whose mailbox we can fill to exact @max_queued = 32 and 33
    transport =
      spawn(fn ->
        receive do
          :halt_now -> :ok
        end
      end)

    on_exit(fn -> Process.exit(transport, :kill) end)

    for i <- 1..33, do: send(transport, {:queued, i})

    base_assigns = %{
      scope: {:workspace, ws},
      position: 0,
      catching_up: true,
      dag_v2: true,
      visible?: fn _row -> true end,
      expand: fn _sock, row -> [row] end
    }

    # 33 queued messages (> 32) pauses catch-up and schedules :catch_up retry without advancing position
    backed_up_socket = ScopeStream.catch_up(test_socket(transport, base_assigns))
    assert backed_up_socket.assigns.catching_up == true
    assert backed_up_socket.assigns.position == 0
    assert_receive :catch_up, 200

    # Dead transport_pid is treated as non-busy and completes catch-up cleanly
    send(transport, :halt_now)
    ref = Process.monitor(transport)
    assert_receive {:DOWN, ^ref, :process, ^transport, :normal}

    caught_up = ScopeStream.catch_up(test_socket(transport, base_assigns))
    assert caught_up.assigns.catching_up == false
    assert caught_up.assigns.position == 1

    # v1-only client (dag_v2: false) catching up or receiving live v2 entry gets upgrade_required
    v1_assigns = %{base_assigns | dag_v2: false}
    upgraded_catchup = ScopeStream.catch_up(test_socket(self(), v1_assigns))
    assert upgraded_catchup.assigns.upgrade_required == true
    assert_receive %Phoenix.Socket.Message{event: "upgrade_required"}

    # While catching_up: true, stored/2 drops live announcements
    still_catching = test_socket(self(), base_assigns)
    assert ScopeStream.stored(still_catching, [%{position: 99}]) == still_catching

    # Once caught up, stored/2 ignores already-seen positions and triggers upgrade_required on live v2 entry for v1 client
    ready_v1 = test_socket(self(), %{v1_assigns | catching_up: false, position: 1})
    assert ScopeStream.stored(ready_v1, [%{position: 1}]) == ready_v1

    live_v2_entry = %{
      position: 2,
      stored_at: 1_700_000_000_000,
      type: ObjectType.authorization_entry_v2(),
      bytes: <<1, 2, 3>>,
      summary: %{
        recipient_account: nil,
        recipient_guest: nil,
        resources: [],
        header_sequence: nil,
        link: nil
      }
    }

    upgraded_live = ScopeStream.stored(ready_v1, [live_v2_entry])
    assert upgraded_live.assigns.upgrade_required == true
    assert_receive %Phoenix.Socket.Message{event: "upgrade_required"}

    # check_revoked stops channel with "removed" push when authorization entry revokes access
    assert {:noreply, ^ready_v1} =
             ScopeStream.check_revoked(ready_v1, [live_v2_entry], fn -> true end)

    assert {:stop, :normal, _} =
             ScopeStream.check_revoked(ready_v1, [live_v2_entry], fn -> false end)

    assert_receive %Phoenix.Socket.Message{event: "removed"}
  end
end
