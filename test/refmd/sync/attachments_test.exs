defmodule Refmd.Sync.AttachmentsTest do
  use RefmdWeb.ConnCase, async: false

  alias Refmd.{AccountsFixtures, ScenarioFixtures}
  alias Refmd.Sync.{Attachments, Quotas}

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})
    ScenarioFixtures.reset_scope_servers()
    File.rm_rf!(Application.fetch_env!(:refmd, Refmd.Storage)[:root])

    prev_quotas = Application.get_env(:refmd, Quotas)
    prev_att = Application.get_env(:refmd, Attachments)

    on_exit(fn ->
      ScenarioFixtures.reset_scope_servers()
      Application.put_env(:refmd, Quotas, prev_quotas || [])
      Application.put_env(:refmd, Attachments, prev_att || [])
    end)

    %{scenario: ScenarioFixtures.sync_scenario()}
  end

  defp authed_conn(conn, user) do
    conn
    |> Phoenix.ConnTest.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
    |> put_req_header("sec-fetch-site", "same-origin")
  end

  defp bootstrap_workspace(scenario, indices) do
    owner = Base.decode64!(scenario["owner"])

    for idx <- indices do
      {:ok, _} = ScenarioFixtures.submit_step(Enum.at(scenario["steps"], idx), owner)
    end

    %{
      owner: owner,
      member: Base.decode64!(scenario["member"]),
      workspace: Base.decode64!(scenario["workspace"]),
      resource: Base.decode64!(scenario["resource"])
    }
  end

  test "enforces chunk size, chunk index, config bounds, idempotency, and federated caching", %{
    scenario: scenario
  } do
    %{owner: owner, member: member, workspace: workspace} =
      bootstrap_workspace(scenario, [0, 1, 2, 3])

    attachment = :crypto.strong_rand_bytes(16)

    Application.put_env(:refmd, Attachments, max_bytes: 2 * 1024 * 1024)
    assert Attachments.max_bytes() == 2 * 1024 * 1024
    assert Attachments.max_chunks() == 2

    Application.put_env(:refmd, Attachments, max_bytes: 1024)
    assert Attachments.max_bytes() == 100 * 1024 * 1024
    assert Attachments.max_chunks() == 100

    Application.put_env(:refmd, Attachments, max_bytes: 2 * 1024 * 1024)
    max_chunk = Attachments.max_chunk()

    assert {:error, :too_large} = Attachments.put_chunk(workspace, attachment, -1, "a", owner)
    assert :ok = Attachments.put_chunk(workspace, attachment, 0, <<>>, owner)
    assert :ok = Attachments.put_chunk(workspace, attachment, 1, "x", owner)
    assert {:error, :too_large} = Attachments.put_chunk(workspace, attachment, 2, "x", owner)

    att2 = :crypto.strong_rand_bytes(16)
    exact_max = :binary.copy(<<0x5A>>, max_chunk)
    assert :ok = Attachments.put_chunk(workspace, att2, 0, exact_max, owner)
    assert {:ok, ^exact_max} = Attachments.get_chunk(workspace, att2, 0)

    assert {:error, :too_large} =
             Attachments.put_chunk(workspace, att2, 1, <<exact_max::binary, 0>>, owner)

    assert :ok = Attachments.put_chunk(workspace, attachment, 1, "x", owner)
    assert {:error, :forbidden} = Attachments.put_chunk(workspace, attachment, 1, "y", owner)
    assert {:error, :forbidden} = Attachments.put_chunk(workspace, attachment, 1, "x", member)

    Attachments.mark_referenced(workspace, attachment, 99)
    assert {:error, :forbidden} = Attachments.put_chunk(workspace, attachment, 1, "x", owner)

    att3 = :crypto.strong_rand_bytes(16)
    assert :ok = Attachments.cache_federated_chunk(workspace, att3, 0, "fed-data", 10)
    assert :ok = Attachments.cache_federated_chunk(workspace, att3, 0, "fed-data", 10)
    assert {:ok, "fed-data"} = Attachments.get_chunk(workspace, att3, 0)

    assert {:error, :too_large} =
             Attachments.cache_federated_chunk(workspace, att3, -1, "bad", 10)

    assert {:error, :too_large} =
             Attachments.cache_federated_chunk(workspace, att3, 0, "bad", 0)

    assert :ok = Attachments.check_manifest_bounds(<<1, 2, 3>>)
    assert :ok = Attachments.check_manifest_v2_bounds(<<1, 2, 3>>)
    assert :pending = Attachments.check_manifest(workspace, <<1, 2, 3>>)
    assert :pending = Attachments.check_manifest_v2(workspace, <<1, 2, 3>>)
  end

  test "AttachmentController returns 400, 403, 404, 413, and 507 on error boundaries", %{
    conn: conn,
    scenario: scenario
  } do
    %{owner: owner, workspace: workspace} = bootstrap_workspace(scenario, [0, 1, 2, 3])
    owner_user = AccountsFixtures.bound_user_fixture(owner)
    outsider = AccountsFixtures.bound_user_fixture(:crypto.strong_rand_bytes(16))
    unbound = AccountsFixtures.user_fixture()

    ws64 = ScenarioFixtures.id64(workspace)
    att64 = ScenarioFixtures.id64(:crypto.strong_rand_bytes(16))

    assert conn
           |> authed_conn(owner_user)
           |> get("/api/workspaces/bad/attachments/#{att64}/chunks/0")
           |> json_response(400)

    assert build_conn()
           |> authed_conn(owner_user)
           |> get("/api/workspaces/#{ws64}/attachments/#{att64}/chunks/-1")
           |> json_response(400)

    assert build_conn()
           |> authed_conn(outsider)
           |> get("/api/workspaces/#{ws64}/attachments/#{att64}/chunks/0")
           |> json_response(403)

    assert build_conn()
           |> authed_conn(unbound)
           |> put_req_header("content-type", "application/octet-stream")
           |> put("/api/workspaces/#{ws64}/attachments/#{att64}/chunks/0", "hello")
           |> json_response(403)

    assert build_conn()
           |> authed_conn(owner_user)
           |> get("/api/workspaces/#{ws64}/attachments/#{att64}/chunks/0")
           |> json_response(404)

    oversized = :binary.copy(<<1>>, Attachments.max_chunk() + 1)

    assert build_conn()
           |> authed_conn(owner_user)
           |> put_req_header("content-type", "application/octet-stream")
           |> put("/api/workspaces/#{ws64}/attachments/#{att64}/chunks/0", oversized)
           |> json_response(413)

    Application.put_env(:refmd, Quotas, workspace_bytes: 1)

    assert build_conn()
           |> authed_conn(owner_user)
           |> put_req_header("content-type", "application/octet-stream")
           |> put("/api/workspaces/#{ws64}/attachments/#{att64}/chunks/0", "hello")
           |> json_response(507)

    assert build_conn()
           |> get("/api/guests/workspaces/#{ws64}/attachments/#{att64}/chunks/0")
           |> json_response(403)

    assert build_conn()
           |> put_req_header("authorization", "Bearer invalid-token")
           |> put_req_header("content-type", "application/octet-stream")
           |> put("/api/guests/workspaces/#{ws64}/attachments/#{att64}/chunks/0", "hi")
           |> json_response(403)
  end
end
