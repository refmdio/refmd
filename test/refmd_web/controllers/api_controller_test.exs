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
  # `steps` brings the state that signed structures of the fixture refer to.
  defp workspace_with_members(steps \\ [0, 1, 2, 3]) do
    scenario = Refmd.ScenarioFixtures.sync_scenario()
    owner = Base.decode64!(scenario["owner"])

    for index <- steps, step = Enum.at(scenario["steps"], index) do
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

  # The share link step brings the authorization state that the fixture's
  # signed invitations refer to.
  @signed_state [0, 1, 2, 3, 4, 5, 9]

  defp invitations do
    Refmd.ScenarioFixtures.sync_scenario()
    |> Map.fetch!("invitations")
  end

  # Invitations are checked at the time they were signed.
  defp at_invitation_time(invitations) do
    Application.put_env(:refmd, :clock, invitations["created"])
    on_exit(fn -> Application.delete_env(:refmd, :clock) end)
  end

  defp invite(user, workspace, grant) do
    signed_in(user)
    |> post(~p"/api/invitations", %{
      "workspace" => workspace,
      "invitation" => grant |> Base.decode64!() |> Base.url_encode64(padding: false)
    })
  end

  test "holds signed invitations for addresses without an account and emails them" do
    %{owner: owner, member: member, workspace: workspace} = workspace_with_members(@signed_state)
    invitations = invitations()
    at_invitation_time(invitations)

    assert invite(owner, workspace, invitations["owner"]) |> json_response(202)
    assert_email_sent(to: "invitee@example.com")
    assert Refmd.Accounts.Invitations.pending?("invitee@example.com")

    [held] = Refmd.Repo.all(Refmd.Accounts.Invitation)
    assert held.inviter_account == owner.account_id
    assert held.grant == Base.decode64!(invitations["owner"])

    # Members who may add members list what the server holds, with the
    # signed invitations, which their clients check.
    grant64 = invitations["owner"] |> Base.decode64!() |> Base.url_encode64(padding: false)

    assert %{
             "invitations" => [
               %{"email" => "invitee@example.com", "invitation" => ^grant64, "accepted" => false}
             ]
           } =
             signed_in(owner)
             |> get(~p"/api/invitations?#{%{workspace: workspace}}")
             |> json_response(200)

    assert signed_in(member)
           |> get(~p"/api/invitations?#{%{workspace: workspace}}")
           |> json_response(403)

    # Only members who may add members invite, and only with invitations
    # their own devices signed.
    assert invite(member, workspace, invitations["member"]) |> json_response(403)
    assert invite(owner, workspace, invitations["member"]) |> json_response(403)
    assert invite(owner, "x", invitations["owner"]) |> json_response(400)

    assert signed_in(owner)
           |> post(~p"/api/invitations", %{"workspace" => workspace, "invitation" => "AAAA"})
           |> json_response(400)

    # Invitations last thirty days.
    Application.put_env(:refmd, :clock, invitations["created"] + 31 * 24 * 60 * 60 * 1000)
    assert invite(owner, workspace, invitations["owner"]) |> json_response(400)
  end

  test "an invited address that already has an account is announced to the managers" do
    %{owner: owner, workspace: workspace} = workspace_with_members(@signed_state)
    invitations = invitations()
    at_invitation_time(invitations)
    account = :crypto.strong_rand_bytes(16)
    {:ok, _} = Refmd.Accounts.bind_account(user_fixture("invitee@example.com"), account)
    Phoenix.PubSub.subscribe(Refmd.PubSub, Refmd.Accounts.Invitations.topic(owner.account_id))

    assert invite(owner, workspace, invitations["owner"]) |> json_response(202)
    assert_receive {:invitation_accepted, %{accepted_account: ^account}}
    assert_no_email_sent()
  end

  test "looks up handles locally, maps remote failures to 502/403, and returns usage for unbound users" do
    prev_fed = Application.get_env(:refmd, Refmd.Federation)
    prev_transport = Application.get_env(:refmd, :federation_transport)

    on_exit(fn ->
      Application.put_env(:refmd, Refmd.Federation, prev_fed || [])

      if prev_transport,
        do: Application.put_env(:refmd, :federation_transport, prev_transport),
        else: Application.delete_env(:refmd, :federation_transport)
    end)

    %{owner: owner, member: member, workspace: ws64} = workspace_with_members()
    {:ok, owner} = Refmd.Accounts.confirm_user(owner, false)
    {:ok, member} = Refmd.Accounts.confirm_user(member, false)
    unbound = user_fixture()

    assert signed_in(owner) |> get("/api/accounts") |> json_response(400)
    assert signed_in(owner) |> get("/api/accounts?handle=invalid") |> json_response(400)
    assert signed_in(unbound) |> get("/api/account/usage") |> json_response(200)

    Application.put_env(:refmd, Refmd.Federation,
      enabled: true,
      server_name: "alpha.test",
      allowlist: [],
      denylist: [],
      allow_loopback: true
    )

    {:ok, _} = Refmd.Federation.Accounts.claim_handle(member, "bobmember")

    assert signed_in(owner)
           |> get("/api/accounts?handle=@bobmember:alpha.test&workspace=#{ws64}")
           |> json_response(200)
           |> Map.fetch!("handle") == "@bobmember:alpha.test"

    assert signed_in(owner)
           |> get("/api/accounts?handle=@missing:alpha.test&workspace=#{ws64}")
           |> json_response(404)

    assert signed_in(owner)
           |> get("/api/accounts?handle=bad-handle&workspace=#{ws64}")
           |> json_response(400)

    Application.put_env(:refmd, :federation_transport, fn _, _, _, _, _ ->
      {:ok, %{status: 500, headers: [], body: ""}}
    end)

    assert signed_in(owner)
           |> get("/api/accounts?handle=@remote:beta.test:8448&workspace=#{ws64}")
           |> json_response(502)

    Application.put_env(:refmd, Refmd.Federation, enabled: false, server_name: "alpha.test")

    assert signed_in(owner)
           |> get("/api/accounts?handle=@remote:beta.test:8448&workspace=#{ws64}")
           |> json_response(403)
  end
end
