defmodule RefmdWeb.RemovalTest do
  @moduledoc """
  A former member's device that joins the workspace learns the entries up to
  its removal; nobody else learns anything (`docs/sync.md`, section 4.1).
  The submissions come from `write_removal_scenario` in the engine's tests.
  """
  use RefmdWeb.ChannelCase, async: false

  alias RefmdWeb.{SocketToken, UserSocket}

  @authorization_entry 16
  @account_record 1

  setup do
    scenario = "test/fixtures/removal_scenario.json" |> File.read!() |> Jason.decode!()

    ids =
      Map.new(
        ~w(owner member stranger later workspace)a,
        &{&1, Base.decode64!(scenario[to_string(&1)])}
      )

    steps =
      Enum.map(scenario["steps"], fn step ->
        step
        |> Map.update!("submission", &Base.decode64!/1)
        |> Map.update!("id", &Base.decode64!/1)
      end)

    # Every submission, through the channel of its scope, as its author.
    authors = %{
      "owner" => ids.owner,
      "member" => ids.member,
      "stranger" => ids.stranger,
      "later" => ids.later
    }

    positions =
      Enum.map(steps, fn step ->
        author = Map.get(authors, step["label"], ids.owner)
        socket = connect!(author)
        topic = step["scope"] <> ":" <> id64(step["id"])
        {:ok, _, channel} = subscribe_and_join(socket, topic, %{"after" => 0})
        ref = push(channel, "submit", {:binary, step["submission"]})
        assert_reply ref, :ok, %{positions: positions}
        {step, positions}
      end)

    flush()
    Map.merge(ids, %{positions: positions})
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

  defp flush do
    receive do
      _ -> flush()
    after
      50 -> :ok
    end
  end

  # Positions and types of an encoded ObjectBatch.
  defp objects(<<length::32, body::binary-size(length), _caught_up::8>>), do: objects(body, [])
  defp objects(<<>>, acc), do: Enum.reverse(acc)

  defp objects(
         <<position::64, _stored::64, type::16, size::32, _::binary-size(size), rest::binary>>,
         acc
       ),
       do: objects(rest, [{position, type} | acc])

  # The last position of the submissions labelled `label`.
  defp last_position(positions, label) do
    positions
    |> Enum.filter(fn {step, _} -> step["label"] == label end)
    |> Enum.flat_map(fn {_, positions} -> positions end)
    |> Enum.max()
  end

  # Positions of authorization entries in the submissions labelled `label`.
  defp entry_positions(positions, label) do
    positions
    |> Enum.filter(fn {step, _} -> step["label"] == label and step["scope"] == "workspace" end)
    |> Enum.flat_map(fn {step, positions} -> Enum.zip(step["types"], positions) end)
    |> Enum.filter(fn {type, _} -> type == @authorization_entry end)
    |> Enum.map(fn {_, position} -> position end)
  end

  test "a former member's device learns the entries up to its removal", context do
    %{member: member, owner: owner, later: later, workspace: workspace, positions: positions} =
      context

    cursor = last_position(positions, "member_added")
    socket = connect!(member)

    assert {:error, %{reason: "removed", entries: entries, accounts: accounts}} =
             subscribe_and_join(socket, "workspace:" <> id64(workspace), %{"after" => cursor})

    # Entries only, after the cursor, up to and including the removal: Dave's
    # addition and Bob's removal, not the key replacement that follows it.
    [removal | _] = entry_positions(positions, "removed")
    expected = entry_positions(positions, "later_added") ++ [removal]
    batch = objects(Base.decode64!(entries))
    assert Enum.map(batch, &elem(&1, 0)) == expected
    assert Enum.all?(batch, fn {_, type} -> type == @authorization_entry end)

    # The records of the accounts those entries name, which it needs to
    # verify them.
    named = Map.new(accounts, &{Base.url_decode64!(&1.account, padding: false), &1.records})
    assert Map.keys(named) |> Enum.sort() == Enum.sort([owner, member, later])

    for {_account, records} <- named do
      assert Enum.all?(objects(Base.decode64!(records)), fn {_, type} ->
               type == @account_record
             end)
    end
  end

  test "nobody else learns anything", context do
    %{member: member, stranger: stranger, owner: owner, workspace: workspace} = context
    cursor = last_position(context.positions, "member_added")
    topic = "workspace:" <> id64(workspace)

    # A stranger, from any position.
    assert {:error, reply} = subscribe_and_join(connect!(stranger), topic, %{"after" => cursor})
    assert reply == %{reason: "forbidden"}

    # The former member, from a position where it was not a member yet, or
    # from the start.
    created = last_position(context.positions, "created")

    for position <- [0, created] do
      assert {:error, reply} = subscribe_and_join(connect!(member), topic, %{"after" => position})
      assert reply == %{reason: "forbidden"}
    end

    # A member joins as before.
    assert {:ok, _, _} = subscribe_and_join(connect!(owner), topic, %{"after" => 0})
  end
end
