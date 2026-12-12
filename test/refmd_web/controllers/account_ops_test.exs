defmodule RefmdWeb.AccountOpsTest do
  use RefmdWeb.ConnCase, async: false

  alias Refmd.Sync.{Publication, Scopes}

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})

    for {_, pid, _, _} <- DynamicSupervisor.which_children(Refmd.Sync.ScopeSupervisor) do
      DynamicSupervisor.terminate_child(Refmd.Sync.ScopeSupervisor, pid)
    end

    :ok
  end

  defp sign_in_conn(conn, user) do
    conn
    |> Plug.Test.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
  end

  test "usage, publications list, sessions list/revoke, and invitation decline work", %{
    conn: conn
  } do
    scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()
    owner = Base.decode64!(scenario["owner"])
    workspace = Base.decode64!(scenario["workspace"])
    resource = Base.decode64!(scenario["resource"])
    [owner_creation, _member_creation, creation | _] = scenario["steps"]

    assert {:ok, _} =
             Scopes.submit(:account, owner, Base.decode64!(owner_creation["submission"]), owner)

    assert {:ok, _} =
             Scopes.submit(:workspace, workspace, Base.decode64!(creation["submission"]), owner)

    user = Refmd.AccountsFixtures.user_fixture()
    {:ok, user} = Refmd.Accounts.bind_account(user, owner, authorize?: false)
    conn = sign_in_conn(conn, user)

    # Storage usage endpoint reports account and workspace bytes.
    ws_id = Base.url_encode64(workspace, padding: false)
    usage = conn |> get(~p"/api/account/usage") |> json_response(200)
    assert usage["account_bytes_used"] > 0

    assert [%{"workspace" => ^ws_id, "bytes_used" => bytes, "attributed_to_you" => true}] =
             usage["workspaces"]

    assert bytes > 0

    # Workspace publications listing returns active publications.
    {:ok, pub} =
      Publication
      |> Ash.Changeset.for_create(:publish, %{
        slug: "test-pub-slug",
        workspace: workspace,
        resource: resource,
        title: "Roadmap",
        html: "<p>Hi</p>",
        listed: true
      })
      |> Ash.create(authorize?: false)

    pubs = conn |> get(~p"/api/workspaces/#{ws_id}/publications") |> json_response(200)

    assert [%{"slug" => "test-pub-slug", "title" => "Roadmap", "listed" => true}] =
             pubs["publications"]

    _ = pub

    # Active sessions list includes current session and supports individual revocation.
    sessions = conn |> get(~p"/api/account/sessions") |> json_response(200)
    assert [session | _] = sessions["sessions"]
    assert session["kind"] == "browser"
    conn |> delete(~p"/api/account/sessions/browser/#{session["id"]}") |> response(204)

    # Invitee can list and decline received invitations.
    invitee = Refmd.AccountsFixtures.user_fixture()

    {:ok, inv} =
      Refmd.Accounts.Invitations.invite(
        to_string(invitee.email),
        owner,
        workspace,
        <<1, 2, 3>>
      )

    invitee_conn = sign_in_conn(build_conn(), invitee)
    received = invitee_conn |> get(~p"/api/account/invitations") |> json_response(200)
    assert [%{"id" => inv_id, "workspace" => ^ws_id}] = received["invitations"]
    assert inv_id == inv.id

    invitee_conn |> post(~p"/api/account/invitations/#{inv.id}/decline", %{}) |> response(204)

    assert %{"invitations" => []} =
             invitee_conn |> get(~p"/api/account/invitations") |> json_response(200)
  end
end
