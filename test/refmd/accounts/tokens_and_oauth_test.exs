defmodule Refmd.Accounts.TokensAndOAuthTest do
  use RefmdWeb.ConnCase, async: false

  import Refmd.AccountsFixtures

  alias Refmd.Accounts
  alias Refmd.Accounts.{ExternalAuth, SignOut, Tokens}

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

  test "builds GitHub authorize URL and guards unconfigured providers" do
    prev_github = Application.get_env(:refmd, :github)

    on_exit(fn ->
      if prev_github,
        do: Application.put_env(:refmd, :github, prev_github),
        else: Application.delete_env(:refmd, :github)
    end)

    Application.delete_env(:refmd, :github)
    assert {:error, :not_configured} = ExternalAuth.authorize_url(:github)

    Application.put_env(:refmd, :github,
      client_id: "gh-client",
      client_secret: "gh-secret",
      redirect_uri: "http://localhost:4000/auth/user/github/callback"
    )

    assert {:ok, %{url: url, session_params: %{state: state}}} =
             ExternalAuth.authorize_url(:github)

    assert String.starts_with?(url, "https://github.com/login/oauth/authorize?")
    assert url =~ "client_id=gh-client"
    assert is_binary(state) and state != ""
  end

  test "AuthController rejects disabled or unknown providers with 404" do
    assert build_conn() |> get("/auth/user/unknown") |> response(404)
    assert build_conn() |> get("/auth/user/unknown/callback") |> response(404)
    assert build_conn() |> get("/auth/user/github") |> response(404)
  end

  test "Tokens rejects non-binary tokens on verify/verify_session and no-ops on revoke" do
    assert :error = Refmd.Accounts.Tokens.verify(nil)
    assert :error = Refmd.Accounts.Tokens.verify_session(nil)
    assert :ok = Refmd.Accounts.Tokens.revoke(nil)
  end
end
