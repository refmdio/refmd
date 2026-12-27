defmodule RefmdWeb.ResourceChannelTest do
  use RefmdWeb.ChannelCase, async: false

  alias Refmd.{AccountsFixtures, ScenarioFixtures}
  alias RefmdWeb.{SocketToken, UserSocket}

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})
    ScenarioFixtures.reset_scope_servers()
    on_exit(fn -> ScenarioFixtures.reset_scope_servers() end)
    %{scenario: ScenarioFixtures.sync_scenario()}
  end

  test "enforces membership and account binding and handles unknown events/info safely", %{
    scenario: scenario
  } do
    owner = Base.decode64!(scenario["owner"])
    workspace = Base.decode64!(scenario["workspace"])
    resource = Base.decode64!(scenario["resource"])
    ws64 = ScenarioFixtures.id64(workspace)
    res64 = ScenarioFixtures.id64(resource)

    for idx <- [0, 1, 2, 3, 4, 5] do
      {:ok, _} = ScenarioFixtures.submit_step(Enum.at(scenario["steps"], idx), owner)
    end

    owner_user = AccountsFixtures.bound_user_fixture(owner)
    stranger = AccountsFixtures.bound_user_fixture(:crypto.strong_rand_bytes(16))
    unbound = AccountsFixtures.user_fixture()

    {:ok, unbound_sock} =
      connect(UserSocket, %{}, connect_info: %{auth_token: SocketToken.issue(unbound)})

    assert {:error, %{reason: "forbidden"}} =
             subscribe_and_join(unbound_sock, "resource:#{ws64}:#{res64}", %{})

    {:ok, stranger_sock} =
      connect(UserSocket, %{}, connect_info: %{auth_token: SocketToken.issue(stranger)})

    assert {:error, %{reason: "forbidden"}} =
             subscribe_and_join(stranger_sock, "resource:bad", %{})

    assert {:error, %{reason: "forbidden"}} =
             subscribe_and_join(stranger_sock, "resource:#{ws64}:#{res64}", %{})

    {:ok, owner_sock} =
      connect(UserSocket, %{}, connect_info: %{auth_token: SocketToken.issue(owner_user)})

    {:ok, _, res_chan} = subscribe_and_join(owner_sock, "resource:#{ws64}:#{res64}", %{})
    push(res_chan, "unknown_event", %{})
    send(res_chan.channel_pid, :unexpected_info)
    assert Process.alive?(res_chan.channel_pid)
  end
end
