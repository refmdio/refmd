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
             Refmd.Accounts.register_without_password("new@example.com", authorize?: false)

    capture_io(fn -> assert Admin.run(["create-user", "new@example.com"]) == 0 end)
    assert {:ok, _} = Refmd.Accounts.get_user_by_email("new@example.com", authorize?: false)
  end

  test "operators change email, clear password, and delete users" do
    user = Refmd.AccountsFixtures.user_fixture()

    {:ok, user} =
      Refmd.Accounts.set_password(
        user,
        "a-long-enough-password",
        "a-long-enough-password",
        authorize?: false
      )

    email = to_string(user.email)
    assert is_binary(user.hashed_password)

    capture_io(fn -> assert Admin.run(["clear-password", email]) == 0 end)
    {:ok, cleared} = Refmd.Accounts.get_user(user.id, authorize?: false)
    assert is_nil(cleared.hashed_password)

    new_email = "renamed-#{System.unique_integer([:positive])}@example.com"
    capture_io(fn -> assert Admin.run(["change-email", email, new_email]) == 0 end)
    assert {:ok, _} = Refmd.Accounts.get_user_by_email(new_email, authorize?: false)

    capture_io(fn -> assert Admin.run(["delete-user", new_email]) == 0 end)
    assert {:error, _} = Refmd.Accounts.get_user_by_email(new_email, authorize?: false)
  end
end
