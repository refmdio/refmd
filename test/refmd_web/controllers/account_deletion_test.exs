defmodule RefmdWeb.AccountDeletionTest do
  use RefmdWeb.ConnCase, async: false

  import Ecto.Query
  import Swoosh.TestAssertions

  alias Refmd.Repo
  alias Refmd.Sync.Scopes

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

  test "user with only a personal workspace deletes account via password", %{conn: conn} do
    scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()
    owner = Base.decode64!(scenario["owner"])
    workspace = Base.decode64!(scenario["workspace"])
    [owner_creation, _member_creation, creation | _] = scenario["steps"]

    assert {:ok, _} =
             Scopes.submit(
               :account,
               owner,
               Base.decode64!(owner_creation["submission"]),
               owner
             )

    assert {:ok, _} =
             Scopes.submit(
               :workspace,
               workspace,
               Base.decode64!(creation["submission"]),
               owner
             )

    user = Refmd.AccountsFixtures.user_fixture()

    {:ok, user} =
      Refmd.Accounts.set_password(
        user,
        "a-long-enough-password",
        "a-long-enough-password",
        authorize?: false
      )

    {:ok, user} = Refmd.Accounts.bind_account(user, owner, authorize?: false)
    conn = sign_in_conn(conn, user)

    preview =
      conn
      |> get(~p"/api/account/deletion-preview")
      |> json_response(200)

    ws_id = Base.url_encode64(workspace, padding: false)
    assert preview["personal_workspaces"] == [ws_id]
    assert preview["blocking_shared_workspaces"] == []

    # Wrong password is rejected.
    conn
    |> post(~p"/api/account/delete", %{"password" => "wrong-password-123"})
    |> json_response(422)

    # Correct password deletes user, personal workspace, and account scope.
    conn
    |> post(~p"/api/account/delete", %{"password" => "a-long-enough-password"})
    |> response(204)

    assert {:error, _} = Refmd.Accounts.get_user(user.id, authorize?: false)

    refute Repo.exists?(
             from(s in "scopes", where: s.kind == "workspace" and s.scope_id == ^workspace)
           )

    refute Repo.exists?(from(s in "scopes", where: s.kind == "account" and s.scope_id == ^owner))
    assert_email_sent(subject: "Your RefMD account has been deleted")
  end

  test "sole owner of a shared workspace is blocked from self-service deletion until resolved", %{
    conn: conn
  } do
    scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()
    owner = Base.decode64!(scenario["owner"])
    member = Base.decode64!(scenario["member"])
    workspace = Base.decode64!(scenario["workspace"])
    [owner_creation, member_creation, creation, add | _] = scenario["steps"]

    for step <- [owner_creation, member_creation, creation, add] do
      kind = String.to_existing_atom(step["scope"])
      id = Base.decode64!(step["id"])
      principal = if kind == :account, do: id, else: owner
      assert {:ok, _} = Scopes.submit(kind, id, Base.decode64!(step["submission"]), principal)
    end

    user = Refmd.AccountsFixtures.user_fixture()

    {:ok, user} =
      Refmd.Accounts.set_password(
        user,
        "a-long-enough-password",
        "a-long-enough-password",
        authorize?: false
      )

    {:ok, user} = Refmd.Accounts.bind_account(user, owner, authorize?: false)
    conn = sign_in_conn(conn, user)

    ws_id = Base.url_encode64(workspace, padding: false)

    preview =
      conn
      |> get(~p"/api/account/deletion-preview")
      |> json_response(200)

    assert preview["blocking_shared_workspaces"] == [ws_id]
    assert preview["personal_workspaces"] == []

    conflict =
      conn
      |> post(~p"/api/account/delete", %{"password" => "a-long-enough-password"})
      |> json_response(409)

    assert conflict["error"] == "blocking_workspaces"
    assert conflict["workspaces"] == [ws_id]

    # Account still exists.
    assert {:ok, _} = Refmd.Accounts.get_user(user.id, authorize?: false)
    _ = member
  end

  test "passwordless user can delete account using emailed confirmation code", %{conn: conn} do
    user = Refmd.AccountsFixtures.user_fixture()
    {:ok, user} = Refmd.Accounts.clear_password(user, authorize?: false)
    conn = sign_in_conn(conn, user)

    conn
    |> post(~p"/api/account/delete/code", %{})
    |> response(204)

    assert_email_sent(fn email ->
      assert email.subject == "Confirm deleting your RefMD account"
      [_, code] = Regex.run(~r/(\d{8})/, email.text_body)
      send(self(), {:code, code})
    end)

    assert_received {:code, code}

    conn
    |> post(~p"/api/account/delete", %{"code" => code})
    |> response(204)

    assert {:error, _} = Refmd.Accounts.get_user(user.id, authorize?: false)
  end
end
