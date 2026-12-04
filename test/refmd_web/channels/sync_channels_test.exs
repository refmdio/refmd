defmodule RefmdWeb.SyncChannelsTest do
  use RefmdWeb.ChannelCase, async: false

  alias RefmdWeb.{SocketToken, UserSocket}

  setup do
    scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()

    steps =
      Enum.map(scenario["steps"], fn step ->
        Map.update!(step, "submission", &Base.decode64!/1)
      end)

    %{
      owner: Base.decode64!(scenario["owner"]),
      member: Base.decode64!(scenario["member"]),
      workspace: Base.decode64!(scenario["workspace"]),
      resource: Base.decode64!(scenario["resource"]),
      steps: steps
    }
  end

  defp id64(id), do: Base.url_encode64(id, padding: false)

  defp connect!(account) do
    user =
      case Refmd.Accounts.get_user_by_account(account) do
        {:ok, user} -> user
        _ -> Refmd.AccountsFixtures.bound_user_fixture(account)
      end

    {:ok, socket} = connect(UserSocket, %{}, connect_info: %{auth_token: SocketToken.issue(user)})
    socket
  end

  defp submit!(socket, submission) do
    ref = push(socket, "submit", {:binary, submission})
    assert_reply ref, :ok, %{positions: positions}
    positions
  end

  defp batch_positions(<<length::32, body::binary-size(length), caught_up::8>>) do
    {positions(body, []), caught_up == 1}
  end

  defp positions(<<>>, acc), do: Enum.reverse(acc)

  defp positions(
         <<position::64, _stored::64, _type::16, size::32, _::binary-size(size), rest::binary>>,
         acc
       ),
       do: positions(rest, [position | acc])

  defp flush do
    receive do
      _ -> flush()
    after
      50 -> :ok
    end
  end

  test "rejects connections without a valid token" do
    assert :error = connect(UserSocket, %{}, connect_info: %{auth_token: "forged"})
    assert :error = connect(UserSocket, %{})
  end

  test "accounts submit to and catch up on their own scope only", context do
    %{owner: owner, member: member, steps: [owner_creation | _]} = context
    socket = connect!(owner)

    assert {:error, %{reason: "forbidden"}} =
             subscribe_and_join(socket, "account:" <> id64(member), %{})

    {:ok, _, account} = subscribe_and_join(socket, "account:" <> id64(owner), %{"after" => 0})
    assert_push "objects", {:binary, empty}
    assert {[], true} = batch_positions(empty)

    positions = submit!(account, owner_creation["submission"])
    assert positions == Enum.to_list(1..length(positions))
    assert_push "objects", {:binary, live}
    assert {^positions, true} = batch_positions(live)

    # A second device catches up from the start.
    {:ok, _, _} = subscribe_and_join(connect!(owner), "account:" <> id64(owner), %{"after" => 2})
    assert_push "objects", {:binary, rest}
    assert {[3, 4, 5], true} = batch_positions(rest)
  end

  test "members join workspaces, receive what is addressed to them, and relay presence",
       context do
    %{owner: owner, member: member, workspace: workspace, steps: steps} = context
    [owner_creation, member_creation, creation, add | _] = steps

    {:ok, _, owner_account} = subscribe_and_join(connect!(owner), "account:" <> id64(owner), %{})
    submit!(owner_account, owner_creation["submission"])

    {:ok, _, member_account} =
      subscribe_and_join(connect!(member), "account:" <> id64(member), %{})

    submit!(member_account, member_creation["submission"])

    topic = "workspace:" <> id64(workspace)
    {:ok, _, owner_channel} = subscribe_and_join(connect!(owner), topic, %{})
    assert [1] = submit!(owner_channel, creation["submission"])
    assert {:error, %{reason: "forbidden"}} = subscribe_and_join(connect!(member), topic, %{})

    flush()
    assert [2, 3] = submit!(owner_channel, add["submission"])
    # The workspace key delivery at position 3 is addressed to the member.
    assert_receive %Phoenix.Socket.Message{
      topic: ^topic,
      event: "objects",
      payload: {:binary, live}
    }

    assert {[2], true} = batch_positions(live)
    flush()
    {:ok, _, member_channel} = subscribe_and_join(connect!(member), topic, %{})

    # The member catches up on the entries and the delivery addressed to it.
    assert_receive %Phoenix.Socket.Message{
      topic: ^topic,
      event: "objects",
      payload: {:binary, batch}
    }

    assert {[1, 2, 3], true} = batch_positions(batch)

    resource_topic = "resource:" <> id64(workspace) <> ":" <> id64(:crypto.strong_rand_bytes(16))
    {:ok, _, owner_presence} = subscribe_and_join(connect!(owner), resource_topic, %{})
    {:ok, _, _member_presence} = subscribe_and_join(connect!(member), resource_topic, %{})
    push(owner_presence, "presence", {:binary, <<1, 2, 3>>})
    assert_broadcast "presence", {:binary, <<1, 2, 3>>}

    ref = push(member_channel, "account_records", {:binary, owner <> <<1::64>>})
    assert_reply ref, :ok, {:binary, records}
    assert {[2, 3, 4], true} = batch_positions(records)
  end

  test "members receive later records of principals' account logs", context do
    %{owner: owner, member: member, workspace: workspace, steps: steps} = context
    [owner_creation, member_creation, creation, add | _] = steps
    owner_device = List.last(steps)

    {:ok, _, owner_account} = subscribe_and_join(connect!(owner), "account:" <> id64(owner), %{})
    submit!(owner_account, owner_creation["submission"])

    {:ok, _, member_account} =
      subscribe_and_join(connect!(member), "account:" <> id64(member), %{})

    submit!(member_account, member_creation["submission"])

    topic = "workspace:" <> id64(workspace)
    {:ok, _, owner_channel} = subscribe_and_join(connect!(owner), topic, %{})
    submit!(owner_channel, creation["submission"])
    submit!(owner_channel, add["submission"])
    {:ok, _, _member_channel} = subscribe_and_join(connect!(member), topic, %{})
    flush()

    submit!(owner_account, owner_device["submission"])

    assert_receive %Phoenix.Socket.Message{
      topic: ^topic,
      event: "account_records",
      payload: {:binary, records}
    }

    assert {[6], true} = batch_positions(records)
  end

  test "members page through the objects of one resource", context do
    %{owner: owner, workspace: workspace, steps: steps} = context
    resource = context.resource

    for {step, index} <- Enum.with_index(Enum.take(steps, 6)) do
      principal = if step["scope"] == "account", do: Base.decode64!(step["id"]), else: owner

      assert {:ok, _} =
               Refmd.Sync.Scopes.submit(
                 String.to_existing_atom(step["scope"]),
                 Base.decode64!(step["id"]),
                 step["submission"],
                 principal
               ),
             "step #{index}"
    end

    topic = "workspace:" <> id64(workspace)
    {:ok, _, channel} = subscribe_and_join(connect!(owner), topic, %{})
    ref = push(channel, "resource", {:binary, resource <> <<0::64>>})
    assert_reply ref, :ok, {:binary, page}
    assert {[first | _] = positions, true} = batch_positions(page)

    ref = push(channel, "resource", {:binary, resource <> <<first::64>>})
    assert_reply ref, :ok, {:binary, rest}
    assert {^positions, true} = {[first | elem(batch_positions(rest), 0)], true}
  end

  test "a connection may hold only a few joins to workspaces that do not exist", %{owner: owner} do
    socket = connect!(owner)

    results =
      for _ <- 1..5 do
        topic = "workspace:" <> id64(:crypto.strong_rand_bytes(16))
        elem(subscribe_and_join(socket, topic, %{}), 0)
      end

    assert results == [:ok, :ok, :ok, :ok, :error]
  end
end
