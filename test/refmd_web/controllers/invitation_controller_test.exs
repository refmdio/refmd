defmodule RefmdWeb.InvitationControllerTest do
  use RefmdWeb.ConnCase, async: false

  alias Refmd.AccountsFixtures

  defp authed_conn(conn, user) do
    conn
    |> Phoenix.ConnTest.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
    |> put_req_header("sec-fetch-site", "same-origin")
    |> put_req_header("accept", "application/json")
  end

  test "validates invitation create, list, resend, and account invitation decline endpoints" do
    user = AccountsFixtures.bound_user_fixture(:crypto.strong_rand_bytes(16))

    assert build_conn()
           |> authed_conn(user)
           |> post("/api/invitations", %{})
           |> json_response(400)

    assert build_conn()
           |> authed_conn(user)
           |> get("/api/invitations")
           |> json_response(400)

    assert build_conn()
           |> authed_conn(user)
           |> post("/api/invitations/resend", %{})
           |> json_response(400)

    assert build_conn()
           |> authed_conn(user)
           |> get("/api/account/invitations")
           |> json_response(200) == %{"invitations" => []}

    assert build_conn()
           |> authed_conn(user)
           |> post("/api/account/invitations/#{Ecto.UUID.generate()}/decline")
           |> json_response(404)
  end

  test "resends pending workspace invitation email for managers and rejects non-managers or missing invitations" do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})
    Refmd.ScenarioFixtures.reset_scope_servers()
    :ets.delete_all_objects(Refmd.RateLimit)

    scenario = Refmd.ScenarioFixtures.sync_scenario()
    owner = Base.decode64!(scenario["owner"])
    member = Base.decode64!(scenario["member"])
    workspace = Base.decode64!(scenario["workspace"])
    ws64 = Refmd.ScenarioFixtures.id64(workspace)

    for idx <- [0, 1, 2, 3] do
      {:ok, _} = Refmd.ScenarioFixtures.submit_step(Enum.at(scenario["steps"], idx), owner)
    end

    owner_user = AccountsFixtures.bound_user_fixture(owner)
    member_user = AccountsFixtures.bound_user_fixture(member)

    {:ok, _} =
      Refmd.Accounts.Invitations.invite("pending-resend@example.com", owner, workspace, <<1, 2>>)

    # Manager resends existing pending invitation -> 204
    assert build_conn()
           |> authed_conn(owner_user)
           |> post("/api/invitations/resend", %{
             "workspace" => ws64,
             "email" => "pending-resend@example.com"
           })
           |> response(204)

    # Non-manager forbidden -> 403
    assert build_conn()
           |> authed_conn(member_user)
           |> post("/api/invitations/resend", %{
             "workspace" => ws64,
             "email" => "pending-resend@example.com"
           })
           |> json_response(403)

    # Missing invitation -> 404
    assert build_conn()
           |> authed_conn(owner_user)
           |> post("/api/invitations/resend", %{
             "workspace" => ws64,
             "email" => "nobody@example.com"
           })
           |> json_response(404)

    # Bad workspace id -> 404
    assert build_conn()
           |> authed_conn(owner_user)
           |> post("/api/invitations/resend", %{
             "workspace" => "not-a-ws-id",
             "email" => "pending-resend@example.com"
           })
           |> json_response(404)
  end
end
