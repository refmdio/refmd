defmodule RefmdWeb.AccountBindingTest do
  use RefmdWeb.ChannelCase, async: false

  import Refmd.AccountsFixtures

  alias Refmd.Accounts
  alias RefmdWeb.{SocketToken, UserSocket}

  setup do
    scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()
    [owner_creation, member_creation | _] = scenario["steps"]

    %{
      owner: Base.decode64!(scenario["owner"]),
      member: Base.decode64!(scenario["member"]),
      workspace: Base.decode64!(scenario["workspace"]),
      steps: scenario["steps"],
      owner_creation: Base.decode64!(owner_creation["submission"]),
      member_creation: Base.decode64!(member_creation["submission"])
    }
  end

  defp id64(id), do: Base.url_encode64(id, padding: false)

  defp connect!(user) do
    {:ok, socket} = connect(UserSocket, %{}, connect_info: %{auth_token: SocketToken.issue(user)})
    socket
  end

  defp submit(channel, submission) do
    ref = push(channel, "submit", {:binary, submission})
    assert_reply ref, status, body
    {status, body}
  end

  test "accepts the token from the authentication subprotocol" do
    user = user_fixture()
    token = SocketToken.issue(user)
    assert {:ok, socket} = connect(UserSocket, %{}, connect_info: %{auth_token: token})
    assert socket.assigns.user_id == user.id
    assert socket.assigns.account == nil
    assert :error = connect(UserSocket, %{}, connect_info: %{auth_token: "forged"})
  end

  test "a new user creates its account scope and is bound to it", context do
    %{owner: owner, owner_creation: creation} = context
    user = user_fixture()
    socket = connect!(user)

    assert {:error, %{reason: "forbidden"}} =
             subscribe_and_join(socket, "workspace:" <> id64(owner), %{})

    {:ok, _, channel} = subscribe_and_join(socket, "account:" <> id64(owner), %{})
    assert {:ok, %{positions: [1 | _]}} = submit(channel, creation)
    assert {:ok, %{account_id: ^owner}} = Accounts.get_user(user.id)

    # The scope is now bound: another user cannot claim it, and the user's
    # next connection carries the account.
    other = connect!(user_fixture())

    assert {:error, %{reason: "forbidden"}} =
             subscribe_and_join(other, "account:" <> id64(owner), %{})

    assert connect!(user).assigns.account == owner
  end

  test "a bound user joins only its own account, unless it resets", context do
    %{owner: owner, member: member, member_creation: member_creation} = context
    user = bound_user_fixture(owner)
    socket = connect!(user)

    assert {:error, %{reason: "forbidden"}} =
             subscribe_and_join(socket, "account:" <> id64(member), %{})

    {:ok, _, channel} =
      subscribe_and_join(socket, "account:" <> id64(member), %{"reset" => true})

    assert {:ok, %{positions: _}} = submit(channel, member_creation)
    assert {:ok, %{account_id: ^member}} = Accounts.get_user(user.id)
  end

  test "a failed first submission binds nothing" do
    user = user_fixture()
    account = :crypto.strong_rand_bytes(16)
    {:ok, _, channel} = subscribe_and_join(connect!(user), "account:" <> id64(account), %{})
    assert {:error, %{reason: "invalid"}} = submit(channel, <<1, 2, 3>>)
    assert {:ok, %{account_id: nil}} = Accounts.get_user(user.id)
  end

  test "every member who may add members learns when an invited address creates its account",
       context do
    %{owner: owner, member: member, workspace: workspace, steps: steps} = context
    [owner_step, member_step, creation, add | _] = steps

    stored = fn step ->
      kind = String.to_existing_atom(step["scope"])
      id = Base.decode64!(step["id"])
      principal = if kind == :account, do: id, else: owner
      {:ok, _} = Refmd.Sync.Scopes.submit(kind, id, Base.decode64!(step["submission"]), principal)
    end

    stored.(owner_step)
    stored.(creation)
    manager = connect!(bound_user_fixture(owner))
    {:ok, _, _} = subscribe_and_join(manager, "account:" <> id64(owner), %{})

    # Another member invited the address; the owner may add members too.
    grant = :crypto.strong_rand_bytes(64)
    inviter = :crypto.strong_rand_bytes(16)
    {:ok, _} = Accounts.Invitations.invite("invitee@example.com", inviter, workspace, grant)
    assert Accounts.Invitations.pending?("invitee@example.com")

    invitee = user_fixture("invitee@example.com")
    {:ok, _, channel} = subscribe_and_join(connect!(invitee), "account:" <> id64(member), %{})
    assert {:ok, _} = submit(channel, Base.decode64!(member_step["submission"]))

    member64 = id64(member)
    workspace64 = id64(workspace)
    grant64 = Base.url_encode64(grant, padding: false)

    assert_push "invitation_accepted", %{
      email: "invitee@example.com",
      account: ^member64,
      workspace: ^workspace64,
      invitation: ^grant64
    }

    refute Accounts.Invitations.pending?("invitee@example.com")

    # The invitee's own devices learn that one invitation waits, and nothing
    # more about it.
    invitee_topic = "account:" <> member64

    assert_receive %Phoenix.Socket.Message{
                     topic: ^invitee_topic,
                     event: "invitations_waiting",
                     payload: %{count: 1}
                   },
                   1000

    # Until the account is a member, the managers' devices are told again
    # whenever they join.
    {:ok, _, _} = subscribe_and_join(manager, "account:" <> id64(owner), %{})
    assert_push "invitation_accepted", %{account: ^member64}

    # Once it is a member, the server forgets the invitation, and the
    # invitee's devices learn that nothing waits any more.
    stored.(add)

    assert_receive %Phoenix.Socket.Message{
                     topic: ^invitee_topic,
                     event: "invitations_waiting",
                     payload: %{count: 0}
                   },
                   1000

    {:ok, _, _} = subscribe_and_join(manager, "account:" <> id64(owner), %{})
    refute_push "invitation_accepted", _
    assert Refmd.Repo.all(Accounts.Invitation) == []
  end

  test "members who may add members dismiss invitations; others cannot", context do
    %{owner: owner, member: member, workspace: workspace, steps: steps} = context

    for step <- Enum.take(steps, 4) do
      kind = String.to_existing_atom(step["scope"])
      id = Base.decode64!(step["id"])
      principal = if kind == :account, do: id, else: owner
      {:ok, _} = Refmd.Sync.Scopes.submit(kind, id, Base.decode64!(step["submission"]), principal)
    end

    {:ok, _} =
      Accounts.Invitations.invite(
        "later@example.com",
        :crypto.strong_rand_bytes(16),
        workspace,
        <<1>>
      )

    dismiss = fn account ->
      socket = connect!(bound_user_fixture(account))
      {:ok, _, channel} = subscribe_and_join(socket, "account:" <> id64(account), %{})

      ref =
        push(channel, "dismiss_invitation", %{
          "email" => "later@example.com",
          "workspace" => id64(workspace)
        })

      assert_reply ref, :ok
    end

    # The member is an editor.
    dismiss.(member)
    assert Accounts.Invitations.pending?("later@example.com")
    dismiss.(owner)
    refute Accounts.Invitations.pending?("later@example.com")
  end

  test "lists the account's workspaces on join and when they change", context do
    %{owner: owner, member: member, workspace: workspace, steps: steps} = context
    [owner_creation, member_creation, creation, add | _] = steps
    workspace64 = id64(workspace)

    submit_step = fn channel, step ->
      assert {:ok, _} = submit(channel, Base.decode64!(step["submission"]))
    end

    owner_user = bound_user_fixture(owner)
    member_user = bound_user_fixture(member)

    {:ok, reply, owner_channel} =
      subscribe_and_join(connect!(owner_user), "account:" <> id64(owner), %{})

    assert reply == %{workspaces: []}
    submit_step.(owner_channel, owner_creation)

    {:ok, %{workspaces: []}, member_channel} =
      subscribe_and_join(connect!(member_user), "account:" <> id64(member), %{})

    submit_step.(member_channel, member_creation)

    {:ok, _, workspace_channel} =
      subscribe_and_join(connect!(owner_user), "workspace:" <> workspace64, %{})

    submit_step.(workspace_channel, creation)
    assert_push "workspaces", %{workspaces: [^workspace64]}

    submit_step.(workspace_channel, add)
    assert_push "workspaces", %{workspaces: [^workspace64]}

    {:ok, reply, _} =
      subscribe_and_join(connect!(member_user), "account:" <> id64(member), %{})

    assert reply == %{workspaces: [workspace64]}
  end
end
