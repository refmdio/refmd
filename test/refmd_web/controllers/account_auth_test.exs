defmodule RefmdWeb.AccountAuthTest do
  use RefmdWeb.ConnCase, async: false

  alias Refmd.Accounts

  defp sign_in_conn(conn, user) do
    conn
    |> Plug.Test.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
  end

  test "a passwordless user can check auth methods and add a password without a current password",
       %{
         conn: conn
       } do
    {:ok, user} = Accounts.register_without_password("oauth@example.com")
    authed = sign_in_conn(conn, user)

    info = authed |> get(~p"/api/account/auth") |> json_response(200)
    assert info["email"] == "oauth@example.com"
    assert info["has_password"] == false
    assert info["passkey_count"] == 0
    assert "password" in info["methods"]

    # Too short is rejected
    err =
      authed
      |> post(~p"/api/account/password", %{
        "password" => "short",
        "password_confirmation" => "short"
      })
      |> json_response(422)

    assert err["error"] == "password_too_short"

    # Setting password without current_password succeeds for passwordless users
    resp =
      authed
      |> post(~p"/api/account/password", %{
        "password" => "a-strong-passphrase-1",
        "password_confirmation" => "a-strong-passphrase-1"
      })

    assert json_response(resp, 200) == %{"has_password" => true}
    authed = recycle(resp)

    info2 = authed |> get(~p"/api/account/auth") |> json_response(200)
    assert info2["has_password"] == true

    # Changing an existing password requires the current password
    err2 =
      authed
      |> post(~p"/api/account/password", %{
        "current_password" => "wrong-password-1234",
        "password" => "another-strong-pass-2",
        "password_confirmation" => "another-strong-pass-2"
      })
      |> json_response(422)

    assert err2["error"] == "current_password_invalid"

    ok2 =
      authed
      |> post(~p"/api/account/password", %{
        "current_password" => "a-strong-passphrase-1",
        "password" => "another-strong-pass-2",
        "password_confirmation" => "another-strong-pass-2"
      })
      |> json_response(200)

    assert ok2 == %{"has_password" => true}
  end

  test "exposes multiple configured OIDC providers on GET /login and GET /api/account/auth", %{
    conn: conn
  } do
    prev_accounts = Application.get_env(:refmd, Refmd.Accounts)
    prev_oidc = Application.get_env(:refmd, :oidc)
    prev_providers = Application.get_env(:refmd, :oidc_providers)

    Application.put_env(:refmd, Refmd.Accounts, login_methods: [:password, :oidc])

    Application.put_env(:refmd, :oidc,
      client_id: "okta-id",
      client_secret: "okta-secret",
      base_url: "https://okta.example.com",
      redirect_uri: "http://localhost:4002/auth/user/oidc/callback",
      name: "Okta"
    )

    Application.put_env(:refmd, :oidc_providers, %{
      "corp" => [
        client_id: "corp-id",
        client_secret: "corp-secret",
        base_url: "https://sso.corp.example",
        redirect_uri: "http://localhost:4002/auth/user/corp/callback",
        name: "Corp SSO"
      ]
    })

    on_exit(fn ->
      Application.put_env(:refmd, Refmd.Accounts, prev_accounts)

      if prev_oidc,
        do: Application.put_env(:refmd, :oidc, prev_oidc),
        else: Application.delete_env(:refmd, :oidc)

      if prev_providers,
        do: Application.put_env(:refmd, :oidc_providers, prev_providers),
        else: Application.delete_env(:refmd, :oidc_providers)
    end)

    login_html = conn |> get(~p"/login") |> html_response(200)
    assert login_html =~ "/auth/user/oidc"
    assert login_html =~ "Okta"
    assert login_html =~ "/auth/user/corp"
    assert login_html =~ "Corp SSO"

    {:ok, user} =
      Accounts.register_with_password(
        "multi@example.com",
        "strong-passphrase-12",
        "strong-passphrase-12"
      )

    {:ok, user} = Accounts.confirm_user(user, true)
    authed = sign_in_conn(build_conn(), user)

    info = authed |> get(~p"/api/account/auth") |> json_response(200)

    assert info["oidc_providers"] == [
             %{"id" => "oidc", "slug" => "oidc", "name" => "Okta"},
             %{"id" => "oidc:corp", "slug" => "corp", "name" => "Corp SSO"}
           ]

    # Unlinking a non-linked named OIDC identity returns 404; invalid slug returns 400.
    assert authed |> delete("/api/account/identities/oidc:corp") |> json_response(404) == %{
             "error" => "not_found"
           }

    assert authed |> delete("/api/account/identities/oidc:BAD!") |> json_response(400) == %{
             "error" => "invalid"
           }
  end
end
