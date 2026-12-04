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

  # A workspace owned by the scenario's owner, with the member as an editor.
  defp workspace_with_members do
    scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()
    owner = Base.decode64!(scenario["owner"])

    for step <- Enum.take(scenario["steps"], 4) do
      kind = String.to_existing_atom(step["scope"])
      id = Base.decode64!(step["id"])
      principal = if kind == :account, do: id, else: owner
      {:ok, _} = Refmd.Sync.Scopes.submit(kind, id, Base.decode64!(step["submission"]), principal)
    end

    %{
      owner: bound_user_fixture(owner),
      member: bound_user_fixture(Base.decode64!(scenario["member"])),
      workspace: scenario["workspace"] |> Base.decode64!() |> Base.url_encode64(padding: false)
    }
  end

  test "members who manage members look up confirmed accounts by email address" do
    %{owner: owner, member: member, workspace: workspace} = workspace_with_members()
    account = :crypto.strong_rand_bytes(16)
    invitee = bound_user_fixture(account)
    query = %{email: to_string(invitee.email), workspace: workspace}

    body = signed_in(owner) |> get(~p"/api/accounts?#{query}") |> json_response(200)
    assert body["account"] == Base.url_encode64(account, padding: false)
    assert <<0, 0, 0, 0, 1>> = Base.decode64!(body["log"])

    assert signed_in(owner)
           |> get(~p"/api/accounts?#{%{query | email: "none@example.com"}}")
           |> json_response(404)

    # The editor role does not hold manage_members.
    assert signed_in(member) |> get(~p"/api/accounts?#{query}") |> json_response(403)
    assert signed_in(user_fixture()) |> get(~p"/api/accounts?#{query}") |> json_response(403)

    assert signed_in(owner)
           |> get(~p"/api/accounts?#{%{email: "x@example.com"}}")
           |> json_response(400)
  end

  test "holds invitations for addresses without an account and emails them" do
    %{owner: owner, member: member, workspace: workspace} = workspace_with_members()

    assert signed_in(owner)
           |> post(~p"/api/invitations", %{"email" => "new@example.com", "workspace" => workspace})
           |> json_response(202)

    assert_email_sent(to: "new@example.com")
    assert Refmd.Accounts.Invitations.pending?("new@example.com")

    assert signed_in(member)
           |> post(~p"/api/invitations", %{
             "email" => "other@example.com",
             "workspace" => workspace
           })
           |> json_response(403)

    assert signed_in(owner)
           |> post(~p"/api/invitations", %{"email" => "new@example.com", "workspace" => "x"})
           |> json_response(400)
  end
end
