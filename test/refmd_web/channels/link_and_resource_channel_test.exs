defmodule RefmdWeb.LinkAndResourceChannelTest do
  use RefmdWeb.ChannelCase, async: false

  alias Refmd.{AccountsFixtures, ScenarioFixtures}
  alias RefmdWeb.{GuestSocket, GuestToken, SocketToken, UserSocket}

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})
    ScenarioFixtures.reset_scope_servers()
    %{scenario: ScenarioFixtures.sync_scenario()}
  end

  test "LinkChannel rejects malformed topics, mismatched workspace/link, unknown events, and delivers live updates",
       %{scenario: scenario} do
    owner = Base.decode64!(scenario["owner"])
    member = Base.decode64!(scenario["member"])
    workspace = Base.decode64!(scenario["workspace"])
    link = Base.decode64!(scenario["link"])
    cert = :crypto.strong_rand_bytes(48)

    for idx <- [0, 1, 2, 3, 4, 5, 9] do
      {:ok, _} = ScenarioFixtures.submit_step(Enum.at(scenario["steps"], idx), owner)
    end

    token = GuestToken.issue(workspace, link, cert)

    {:ok, socket} = connect(GuestSocket, %{}, connect_info: %{auth_token: token})

    # Malformed topic & wrong workspace/link rejected
    assert {:error, %{reason: "forbidden"}} = subscribe_and_join(socket, "link:bad", %{})

    other64 = ScenarioFixtures.id64(:crypto.strong_rand_bytes(16))
    ws64 = ScenarioFixtures.id64(workspace)
    link64 = ScenarioFixtures.id64(link)

    assert {:error, %{reason: "forbidden"}} =
             subscribe_and_join(socket, "link:#{other64}:#{link64}", %{})

    assert {:error, %{reason: "forbidden"}} =
             subscribe_and_join(socket, "link:#{ws64}:#{other64}", %{})

    # Valid join succeeds; unknown event returns invalid; account_records replies; unknown info is safe
    {:ok, _, channel} = subscribe_and_join(socket, "link:#{ws64}:#{link64}", %{"after" => 0})
    assert_push "objects", {:binary, _catchup}
    ref = push(channel, "unknown_event", %{})
    assert_reply ref, :error, %{reason: "invalid"}

    ref2 = push(channel, "account_records", {:binary, <<owner::binary-size(16), 0::64>>})
    assert_reply ref2, :ok, {:binary, _batch}

    send(channel.channel_pid, {:account_updated, owner})
    send(channel.channel_pid, :unexpected_message)
    assert Process.alive?(channel.channel_pid)

    # Live {:stored, entries} delivery on link channel
    snapshot_sub = Base.decode64!(scenario["snapshot"])
    {:ok, [{expected_type, expected_bytes}]} = Refmd.Sync.Codec.decode_submission(snapshot_sub)
    assert {:ok, _} = Refmd.Sync.Scopes.submit(:workspace, workspace, snapshot_sub, member)
    assert_push "objects", {:binary, payload}

    assert <<body_len::32, body::binary-size(body_len), _caught_up::8>> = payload

    assert <<_pos::64, _stored::64, ^expected_type::16, bytes_len::32,
             ^expected_bytes::binary-size(bytes_len)>> = body

    assert Process.alive?(channel.channel_pid)
  end

  test "ResourceChannel enforces membership/binding and handles unknown events/info", %{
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

    # Unbound user (account: nil) forbidden
    {:ok, unbound_sock} =
      connect(UserSocket, %{}, connect_info: %{auth_token: SocketToken.issue(unbound)})

    assert {:error, %{reason: "forbidden"}} =
             subscribe_and_join(unbound_sock, "resource:#{ws64}:#{res64}", %{})

    # Malformed topic & non-member forbidden
    {:ok, stranger_sock} =
      connect(UserSocket, %{}, connect_info: %{auth_token: SocketToken.issue(stranger)})

    assert {:error, %{reason: "forbidden"}} =
             subscribe_and_join(stranger_sock, "resource:bad", %{})

    assert {:error, %{reason: "forbidden"}} =
             subscribe_and_join(stranger_sock, "resource:#{ws64}:#{res64}", %{})

    # Member joins cleanly; unknown event and info are safe
    {:ok, owner_sock} =
      connect(UserSocket, %{}, connect_info: %{auth_token: SocketToken.issue(owner_user)})

    {:ok, _, res_chan} = subscribe_and_join(owner_sock, "resource:#{ws64}:#{res64}", %{})
    push(res_chan, "unknown_event", %{})
    send(res_chan.channel_pid, :unexpected_info)
    assert Process.alive?(res_chan.channel_pid)
  end
end
