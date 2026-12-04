defmodule RefmdWeb.ApiControllerTest do
  use RefmdWeb.ConnCase, async: false

  import Swoosh.TestAssertions
  import Refmd.AccountsFixtures

  defp signed_in(user) do
    build_conn()
    |> Phoenix.ConnTest.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
  end

  test "issues socket tokens that name the user" do
    account = :crypto.strong_rand_bytes(16)
    user = bound_user_fixture(account)
    body = signed_in(user) |> post(~p"/api/socket-token") |> json_response(200)
    assert body["account"] == Base.url_encode64(account, padding: false)
    assert {:ok, user_id} = RefmdWeb.SocketToken.verify(body["token"])
    assert user_id == user.id
  end

  test "rejects requests without a session or access token" do
    assert build_conn() |> post(~p"/api/socket-token") |> json_response(401)

    assert build_conn()
           |> put_req_header("authorization", "Bearer forged")
           |> post(~p"/api/socket-token")
           |> json_response(401)
  end

  test "looks up bound accounts by email address" do
    inviter = bound_user_fixture(:crypto.strong_rand_bytes(16))
    account = :crypto.strong_rand_bytes(16)
    invitee = bound_user_fixture(account)

    body =
      signed_in(inviter)
      |> get(~p"/api/accounts?#{%{email: to_string(invitee.email)}}")
      |> json_response(200)

    assert body["account"] == Base.url_encode64(account, padding: false)
    assert <<0, 0, 0, 0, 1>> = Base.decode64!(body["log"])

    assert signed_in(inviter)
           |> get(~p"/api/accounts?email=none@example.com")
           |> json_response(404)

    unbound = user_fixture()

    assert signed_in(unbound)
           |> get(~p"/api/accounts?#{%{email: to_string(invitee.email)}}")
           |> json_response(404)
  end

  test "holds invitations for addresses without an account and emails them" do
    inviter = bound_user_fixture(:crypto.strong_rand_bytes(16))
    workspace = Base.url_encode64(:crypto.strong_rand_bytes(16), padding: false)

    assert signed_in(inviter)
           |> post(~p"/api/invitations", %{"email" => "new@example.com", "workspace" => workspace})
           |> json_response(202)

    assert_email_sent(to: "new@example.com")
    assert Refmd.Accounts.Invitations.pending?("new@example.com")

    assert signed_in(inviter)
           |> post(~p"/api/invitations", %{"email" => "new@example.com", "workspace" => "x"})
           |> json_response(400)
  end
end
