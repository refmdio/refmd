defmodule RefmdWeb.AccountSecurityTest do
  use RefmdWeb.ConnCase, async: false

  import Swoosh.TestAssertions

  alias Refmd.Accounts
  alias Refmd.Accounts.Passkey

  setup do
    :ets.delete_all_objects(Refmd.RateLimit)
    :ok
  end

  defp sign_in_conn(conn, user) do
    conn
    |> Plug.Test.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
  end

  defp with_password(user, pw \\ "a-long-enough-password") do
    {:ok, updated} = Accounts.set_password(user, pw, pw)
    updated
  end

  test "unauthenticated password reset verifies code, updates password, and signs out old tokens",
       %{conn: conn} do
    user = Refmd.AccountsFixtures.user_fixture() |> with_password()
    email = to_string(user.email)
    old_token = RefmdWeb.SocketToken.issue(user)

    conn
    |> post(~p"/login/password/reset/request", %{"email" => email})
    |> redirected_to()

    assert_email_sent(fn mail ->
      assert mail.subject == "Reset your RefMD password"
      [_, code] = Regex.run(~r/(\d{8})/, mail.text_body)
      send(self(), {:reset_code, code})
    end)

    assert_received {:reset_code, code}

    Process.sleep(5)

    conn
    |> post(~p"/login/password/reset", %{
      "email" => email,
      "code" => code,
      "password" => "brand-new-strong-password",
      "password_confirmation" => "brand-new-strong-password"
    })
    |> redirected_to()

    # Old token is revoked by password reset.
    {:ok, refreshed} = Accounts.get_user(user.id)

    assert Refmd.Accounts.SignOut.revoked?(
             refreshed,
             DateTime.to_unix(user.inserted_at, :millisecond)
           )

    _ = old_token

    # New password signs in cleanly.
    assert {:ok, _} = Refmd.Accounts.Password.sign_in(email, "brand-new-strong-password")
  end

  test "signed-in user can reset forgotten password via code and remove password when other methods exist",
       %{conn: conn} do
    user = Refmd.AccountsFixtures.user_fixture() |> with_password()
    conn = sign_in_conn(conn, user)

    conn |> post(~p"/api/account/password/reset/code", %{}) |> response(204)

    assert_email_sent(fn mail ->
      [_, code] = Regex.run(~r/(\d{8})/, mail.text_body)
      send(self(), {:signed_in_code, code})
    end)

    assert_received {:signed_in_code, code}

    conn =
      conn
      |> post(~p"/api/account/password", %{
        "reset_code" => code,
        "password" => "another-strong-password",
        "password_confirmation" => "another-strong-password"
      })

    assert %{"has_password" => true} = json_response(conn, 200)

    # Removing password succeeds when email_code is enabled.
    {:ok, updated} = Accounts.get_user(user.id)
    conn = sign_in_conn(build_conn(), updated)

    assert %{"has_password" => false} =
             conn |> delete(~p"/api/account/password") |> json_response(200)
  end

  test "passkeys can be listed, renamed, and deleted with lockout protection", %{conn: conn} do
    previous = Application.get_env(:refmd, Refmd.Accounts)

    Application.put_env(
      :refmd,
      Refmd.Accounts,
      Keyword.put(previous || [], :login_methods, [:password, :passkey])
    )

    on_exit(fn -> Application.put_env(:refmd, Refmd.Accounts, previous) end)

    user = Refmd.AccountsFixtures.user_fixture()

    {:ok, pk} =
      %Passkey{}
      |> Passkey.create_changeset(%{
        user_id: user.id,
        credential_id: :crypto.strong_rand_bytes(16),
        public_key: :crypto.strong_rand_bytes(32),
        sign_count: 0,
        label: "Laptop"
      })
      |> Refmd.Repo.insert()

    conn = sign_in_conn(conn, user)

    list = conn |> get(~p"/api/account/passkeys") |> json_response(200)
    assert [%{"id" => id, "label" => "Laptop"}] = list["passkeys"]
    assert id == pk.id

    renamed =
      conn
      |> patch(~p"/api/account/passkeys/#{pk.id}", %{"label" => "Work YubiKey"})
      |> json_response(200)

    assert renamed["label"] == "Work YubiKey"

    # Cannot delete the sole remaining sign-in method.
    assert %{"error" => "last_method"} =
             conn |> delete(~p"/api/account/passkeys/#{pk.id}") |> json_response(422)

    # Once a password is set, passkey deletion succeeds.
    user = with_password(user)
    conn = sign_in_conn(build_conn(), user)
    conn |> delete(~p"/api/account/passkeys/#{pk.id}") |> response(204)
    assert %{"passkeys" => []} = conn |> get(~p"/api/account/passkeys") |> json_response(200)
  end

  test "email address change verifies new email, checks password, updates email, and notifies old email",
       %{conn: conn} do
    user = Refmd.AccountsFixtures.user_fixture() |> with_password()
    old_email = to_string(user.email)
    new_email = "changed-#{System.unique_integer([:positive])}@example.com"
    conn = sign_in_conn(conn, user)

    conn |> post(~p"/api/account/email/request", %{"email" => new_email}) |> response(204)

    assert_email_sent(fn mail ->
      assert mail.subject == "Confirm your new RefMD email address"
      [_, code] = Regex.run(~r/(\d{8})/, mail.text_body)
      send(self(), {:email_code, code})
    end)

    assert_received {:email_code, code}

    # Wrong current password rejected.
    assert %{"error" => "current_password_invalid"} =
             conn
             |> post(~p"/api/account/email/confirm", %{
               "email" => new_email,
               "code" => code,
               "current_password" => "wrong-password"
             })
             |> json_response(422)

    # Correct password + code updates email and notifies previous address.
    assert %{"email" => ^new_email} =
             conn
             |> post(~p"/api/account/email/confirm", %{
               "email" => new_email,
               "code" => code,
               "current_password" => "a-long-enough-password"
             })
             |> json_response(200)

    assert_email_sent(
      to: [{"", old_email}],
      subject: "Your RefMD email address was changed"
    )
  end

  test "linking an external provider validates strategy and remembers return_to", %{conn: conn} do
    user = Refmd.AccountsFixtures.user_fixture() |> with_password()
    signed_in = sign_in_conn(conn, user)

    # Unknown provider returns 404.
    assert signed_in |> get(~p"/account/link/unknown") |> response(404)

    # Disabled GitHub returns 404.
    assert signed_in |> get(~p"/account/link/github") |> response(404)

    # When GitHub is configured, unauthenticated users go to /login, while
    # signed-in users go to /auth/user/github with return_to=/settings/account.
    prev_github = Application.get_env(:refmd, :github)
    prev_accounts = Application.get_env(:refmd, Refmd.Accounts, [])

    Application.put_env(:refmd, :github,
      client_id: "cid",
      client_secret: "csecret",
      redirect_uri: "http://localhost:4000/auth/user/github/callback"
    )

    Application.put_env(
      :refmd,
      Refmd.Accounts,
      Keyword.put(prev_accounts, :login_methods, [:password, :email_code, :github])
    )

    on_exit(fn ->
      if prev_github,
        do: Application.put_env(:refmd, :github, prev_github),
        else: Application.delete_env(:refmd, :github)

      Application.put_env(:refmd, Refmd.Accounts, prev_accounts)
    end)

    anon_conn = get(conn, ~p"/account/link/github")
    assert redirected_to(anon_conn) == "/login"
    assert get_session(anon_conn, :return_to) == "/account/link/github"

    authed_conn = get(signed_in, ~p"/account/link/github")
    assert redirected_to(authed_conn) == "/auth/user/github"
    assert get_session(authed_conn, :return_to) == "/settings/account"
    assert get_session(authed_conn, :linking_user_id) == user.id
  end

  test "returns 400/404/422 for invalid or missing identity, passkey, email, and session operations" do
    user = Refmd.AccountsFixtures.user_fixture()
    missing_uuid = Ecto.UUID.generate()

    authed = fn ->
      build_conn()
      |> sign_in_conn(user)
      |> put_req_header("sec-fetch-site", "same-origin")
      |> put_req_header("accept", "application/json")
    end

    assert authed.() |> delete("/api/account/identities/invalid!") |> json_response(400)
    assert authed.() |> delete("/api/account/identities/github") |> json_response(404)

    assert authed.()
           |> patch("/api/account/passkeys/#{missing_uuid}", %{"label" => "Key"})
           |> json_response(404)

    assert authed.() |> delete("/api/account/passkeys/#{missing_uuid}") |> json_response(404)

    assert authed.()
           |> post("/api/account/email/request", %{"email" => ""})
           |> json_response(422)

    assert authed.()
           |> post("/api/account/email/confirm", %{
             "email" => "new@example.com",
             "code" => "000000"
           })
           |> json_response(422)

    assert authed.() |> delete("/api/account/sessions/invalid/123") |> json_response(400)
    assert authed.() |> delete("/api/account/sessions/browser/missing-jti") |> json_response(404)

    assert authed.()
           |> delete("/api/account/sessions/oauth/#{missing_uuid}")
           |> json_response(404)
  end

  test "handles identity unlink 204/422, duplicate email change 409, and invalid password 422" do
    alias Refmd.Accounts.UserIdentity

    prev_accounts = Application.get_env(:refmd, Refmd.Accounts)
    prev_github = Application.get_env(:refmd, :github)

    on_exit(fn ->
      Application.put_env(:refmd, Refmd.Accounts, prev_accounts)

      if prev_github,
        do: Application.put_env(:refmd, :github, prev_github),
        else: Application.delete_env(:refmd, :github)
    end)

    user = Refmd.AccountsFixtures.user_fixture() |> with_password()
    other = Refmd.AccountsFixtures.user_fixture()

    Refmd.Repo.insert!(%UserIdentity{
      user_id: user.id,
      strategy: "github",
      uid: "gh-unlink-1"
    })

    Application.put_env(:refmd, :github,
      client_id: "cid",
      client_secret: "csecret",
      redirect_uri: "http://localhost:4000/auth/user/github/callback"
    )

    Application.put_env(:refmd, Refmd.Accounts, login_methods: [:password, :github])

    authed = fn ->
      build_conn()
      |> sign_in_conn(user)
      |> put_req_header("sec-fetch-site", "same-origin")
      |> put_req_header("accept", "application/json")
    end

    # Invalid password change -> 422
    assert authed.()
           |> post("/api/account/password", %{
             "current_password" => "wrong-password",
             "password" => "new-strong-password-1",
             "password_confirmation" => "new-strong-password-1"
           })
           |> json_response(422)

    # Email change to already-taken email -> 409
    assert authed.()
           |> post("/api/account/email/request", %{"email" => to_string(other.email)})
           |> json_response(409)

    # Unlink github succeeds when password is still enabled -> 204
    assert authed.() |> delete("/api/account/identities/github") |> response(204)

    # Re-insert github and disable password -> unlinking last method returns 422
    Refmd.Repo.insert!(%UserIdentity{
      user_id: user.id,
      strategy: "github",
      uid: "gh-unlink-2"
    })

    Application.put_env(:refmd, Refmd.Accounts, login_methods: [:github])
    assert authed.() |> delete("/api/account/identities/github") |> json_response(422)
  end
end
