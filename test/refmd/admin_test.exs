defmodule Refmd.AdminTest do
  use RefmdWeb.ChannelCase, async: false

  import ExUnit.CaptureIO

  alias Refmd.Admin

  test "operators list, disable, and enable users" do
    user = Refmd.AccountsFixtures.user_fixture()
    email = to_string(user.email)

    listing = capture_io(fn -> assert Admin.run(["users"]) == 0 end)
    assert listing =~ email <> "\tenabled"

    token = RefmdWeb.SocketToken.issue(user)
    assert {:ok, _} = connect(RefmdWeb.UserSocket, %{}, connect_info: %{auth_token: token})

    # Tokens are compared at millisecond precision.
    Process.sleep(5)
    capture_io(fn -> assert Admin.run(["disable", email]) == 0 end)
    assert :error = connect(RefmdWeb.UserSocket, %{}, connect_info: %{auth_token: token})
    assert capture_io(fn -> Admin.run(["users"]) end) =~ email <> "\tdisabled"

    capture_io(fn -> assert Admin.run(["enable", email]) == 0 end)
    # Pre-disable tokens remain revoked after re-enabling; a freshly issued token works.
    assert :error = connect(RefmdWeb.UserSocket, %{}, connect_info: %{auth_token: token})
    Process.sleep(5)
    fresh_token = RefmdWeb.SocketToken.issue(user)
    assert {:ok, _} = connect(RefmdWeb.UserSocket, %{}, connect_info: %{auth_token: fresh_token})

    Process.sleep(5)
    capture_io(fn -> assert Admin.run(["sign-out", email]) == 0 end)
    assert :error = connect(RefmdWeb.UserSocket, %{}, connect_info: %{auth_token: fresh_token})

    assert capture_io(:stderr, fn -> assert Admin.run(["disable", "nobody@example.com"]) == 1 end) =~
             "No user"

    assert capture_io(:stderr, fn -> assert Admin.run(["unknown"]) == 2 end) =~ "admin users"
  end

  test "operators create users while registration needs an invitation" do
    previous = Application.get_env(:refmd, Refmd.Accounts)

    Application.put_env(
      :refmd,
      Refmd.Accounts,
      Keyword.put(previous || [], :registration, :invite_only)
    )

    on_exit(fn -> Application.put_env(:refmd, Refmd.Accounts, previous) end)

    assert {:error, _} =
             Refmd.Accounts.register_without_password("new@example.com")

    capture_io(fn -> assert Admin.run(["create-user", "new@example.com"]) == 0 end)
    assert {:ok, _} = Refmd.Accounts.get_user_by_email("new@example.com")
  end

  test "operators change email, clear password, and delete users" do
    user = Refmd.AccountsFixtures.user_fixture()

    {:ok, user} =
      Refmd.Accounts.set_password(
        user,
        "a-long-enough-password",
        "a-long-enough-password"
      )

    email = to_string(user.email)
    assert is_binary(user.hashed_password)

    capture_io(fn -> assert Admin.run(["clear-password", email]) == 0 end)
    {:ok, cleared} = Refmd.Accounts.get_user(user.id)
    assert is_nil(cleared.hashed_password)

    new_email = "renamed-#{System.unique_integer([:positive])}@example.com"
    capture_io(fn -> assert Admin.run(["change-email", email, new_email]) == 0 end)
    assert {:ok, _} = Refmd.Accounts.get_user_by_email(new_email)

    capture_io(fn -> assert Admin.run(["delete-user", new_email]) == 0 end)
    assert {:error, _} = Refmd.Accounts.get_user_by_email(new_email)
  end

  test "operators run login-code, usage, retention, workspaces, delete-workspace, and federation blocklist commands" do
    email = "admin-cli-#{System.unique_integer([:positive])}@example.com"
    new_email = "admin-cli-renamed-#{System.unique_integer([:positive])}@example.com"

    assert capture_io(fn -> assert Admin.run(["create-user", email]) == 0 end) =~
             "#{email} created."

    assert capture_io(:stderr, fn -> assert Admin.run(["create-user", ""]) == 1 end) =~
             "Could not create"

    assert capture_io(fn -> assert Admin.run(["login-code", email]) == 0 end) =~
             "Login code for #{email}:"

    assert capture_io(:stderr, fn -> assert Admin.run(["login-code", "no@example.com"]) == 1 end) =~
             "No user"

    assert capture_io(:stderr, fn -> assert Admin.run(["sign-out", "no@example.com"]) == 1 end) =~
             "No user"

    assert capture_io(:stderr, fn ->
             assert Admin.run(["clear-password", "no@example.com"]) == 1
           end) =~ "No user"

    assert capture_io(fn -> assert Admin.run(["change-email", email, new_email]) == 0 end) =~
             "changed to #{new_email}"

    assert capture_io(:stderr, fn ->
             assert Admin.run(["change-email", "no@example.com", "x@example.com"]) == 1
           end) =~ "No user"

    assert capture_io(fn -> assert Admin.run(["usage"]) == 0 end) |> is_binary()
    assert capture_io(fn -> assert Admin.run(["retention"]) == 0 end) =~ "Retention applied."
    assert capture_io(fn -> assert Admin.run(["workspaces"]) == 0 end) |> is_binary()
    assert capture_io(fn -> assert Admin.run(["workspaces", new_email]) == 0 end) == ""

    assert capture_io(:stderr, fn -> assert Admin.run(["workspaces", "no@example.com"]) == 1 end) =~
             "No user"

    ws64 = Refmd.ScenarioFixtures.id64(:crypto.strong_rand_bytes(16))
    assert capture_io(fn -> assert Admin.run(["delete-workspace", ws64]) == 0 end) =~ "purged."

    assert capture_io(:stderr, fn -> assert Admin.run(["delete-workspace", "bad-id"]) == 1 end) =~
             "Invalid workspace id"

    srv = "spam-#{System.unique_integer([:positive])}.example"
    assert Refmd.Federation.Config.peer_allowed?(srv)

    assert capture_io(fn ->
             assert Admin.run(["federation", "block", srv, "abuse", "report"]) == 0
           end) =~ "Blocked federation server"

    refute Refmd.Federation.Config.peer_allowed?(srv)
    assert capture_io(fn -> assert Admin.run(["federation", "blocked"]) == 0 end) =~ srv

    assert capture_io(fn -> assert Admin.run(["federation", "unblock", srv]) == 0 end) =~
             "Unblocked"

    assert Refmd.Federation.Config.peer_allowed?(srv)

    assert capture_io(:stderr, fn -> assert Admin.run(["federation", "unblock", srv]) == 1 end) =~
             "not in the dynamic blocklist"

    assert capture_io(fn -> assert Admin.run(["delete-user", new_email]) == 0 end) =~ "deleted."

    assert capture_io(:stderr, fn -> assert Admin.run(["delete-user", new_email]) == 1 end) =~
             "No user"
  end

  test "operators list workspaces with owner and member roles for bound users" do
    Refmd.ScenarioFixtures.reset_scope_servers()
    scenario = Refmd.ScenarioFixtures.sync_scenario()
    owner = Base.decode64!(scenario["owner"])
    member = Base.decode64!(scenario["member"])

    for idx <- [0, 1, 2, 3] do
      {:ok, _} = Refmd.ScenarioFixtures.submit_step(Enum.at(scenario["steps"], idx), owner)
    end

    owner_user = Refmd.AccountsFixtures.bound_user_fixture(owner)
    member_user = Refmd.AccountsFixtures.bound_user_fixture(member)

    out_owner =
      capture_io(fn ->
        assert Admin.run(["workspaces", to_string(owner_user.email)]) == 0
      end)

    assert out_owner =~ "\towner\t"

    out_member =
      capture_io(fn ->
        assert Admin.run(["workspaces", to_string(member_user.email)]) == 0
      end)

    assert out_member =~ "\tmember\t"

    out_all = capture_io(fn -> assert Admin.run(["workspaces"]) == 0 end)
    assert out_all =~ "\tactive\t"

    usage_out = capture_io(fn -> assert Admin.run(["usage"]) == 0 end)
    assert usage_out =~ "workspace\t"

    assert capture_io(:stderr, fn ->
             assert Admin.run(["change-email", to_string(owner_user.email), ""]) == 1
           end) =~ "Could not change email"

    assert capture_io(:stderr, fn ->
             assert Admin.run(["federation", "block", "127.0.0.1"]) == 1
           end) =~ "Could not block"

    # Sole owner of a shared workspace refuses non-forced deletion and succeeds with --force
    assert capture_io(:stderr, fn ->
             assert Admin.run(["delete-user", to_string(owner_user.email)]) == 1
           end) =~ "sole owner of shared workspace"

    assert capture_io(fn ->
             assert Admin.run(["delete-user", to_string(owner_user.email), "--force"]) == 0
           end) =~ "deleted."
  end
end
