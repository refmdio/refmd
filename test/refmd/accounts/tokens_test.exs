defmodule Refmd.Accounts.TokensTest do
  use Refmd.DataCase, async: false

  import Refmd.AccountsFixtures

  alias Refmd.Accounts
  alias Refmd.Accounts.{SignOut, Tokens}

  test "issues, verifies, and revokes browser session tokens" do
    user = user_fixture()

    {:ok, token} = Tokens.issue(user)
    assert {:ok, loaded} = Tokens.verify(token)
    assert loaded.id == user.id

    assert :error = Tokens.verify("forged-token")

    assert :ok = Tokens.revoke(token)
    assert :error = Tokens.verify(token)
  end

  test "rejects session tokens after user is disabled or signed out everywhere" do
    user = user_fixture()

    {:ok, token} = Tokens.issue(user)
    assert {:ok, _} = Tokens.verify(token)

    {:ok, disabled} = Accounts.disable_user(user)
    assert :error = Tokens.verify(token)

    {:ok, reenabled} = Accounts.enable_user(disabled)
    assert {:ok, _} = Tokens.verify(token)

    Process.sleep(5)
    {:ok, _} = SignOut.everywhere(reenabled)
    assert :error = Tokens.verify(token)
  end

  test "rejects non-binary tokens on verify/verify_session and no-ops on revoke" do
    assert :error = Tokens.verify(nil)
    assert :error = Tokens.verify_session(nil)
    assert :ok = Tokens.revoke(nil)
  end
end
