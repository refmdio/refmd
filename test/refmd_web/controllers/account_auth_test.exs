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
    {:ok, user} = Accounts.register_without_password("oauth@example.com", authorize?: false)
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
end
