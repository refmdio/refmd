defmodule RefmdWeb.AttachmentControllerTest do
  use RefmdWeb.ChannelCase, async: false

  import Phoenix.ConnTest
  import Plug.Conn

  alias Refmd.Sync.Scopes

  @endpoint RefmdWeb.Endpoint

  setup do
    # Chunks are files; the database sandbox does not roll them back.
    File.rm_rf!(Application.fetch_env!(:refmd, Refmd.Storage)[:root])

    scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()
    owner = Base.decode64!(scenario["owner"])

    for index <- [0, 1, 2, 3, 4, 5] do
      step = Enum.at(scenario["steps"], index)
      kind = String.to_existing_atom(step["scope"])
      id = Base.decode64!(step["id"])
      principal = if kind == :account, do: id, else: owner
      assert {:ok, _} = Scopes.submit(kind, id, Base.decode64!(step["submission"]), principal)
    end

    member = Base.decode64!(scenario["member"])
    user = Refmd.AccountsFixtures.bound_user_fixture(member)
    %{scenario: scenario, user: user, member: member}
  end

  # Signed in through the session, as the web client is.
  defp authed(user) do
    build_conn()
    |> Plug.Test.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
  end

  test "chunks are uploaded, downloaded, and required by the manifest", context do
    %{scenario: scenario, user: user, member: member} = context
    workspace = Base.decode64!(scenario["workspace"])
    attachment = scenario["attachment"]

    path = fn index ->
      "/api/workspaces/#{Base.url_encode64(workspace, padding: false)}/attachments/" <>
        "#{Base.url_encode64(Base.decode64!(attachment["id"]), padding: false)}/chunks/#{index}"
    end

    manifest = Base.decode64!(attachment["submission"])
    assert {:error, %{reason: :pending}} = Scopes.submit(:workspace, workspace, manifest, member)

    for {chunk, index} <- Enum.with_index(attachment["chunks"]) do
      conn =
        authed(user)
        |> put_req_header("content-type", "application/octet-stream")
        |> put(path.(index), Base.decode64!(chunk))

      assert conn.status == 204
    end

    conn = authed(user) |> get(path.(0))
    assert conn.status == 200
    assert conn.resp_body == Base.decode64!(hd(attachment["chunks"]))

    assert {:ok, [_]} = Scopes.submit(:workspace, workspace, manifest, member)

    # Chunks that a manifest refers to cannot be replaced, even by their
    # uploader.
    conn =
      authed(user)
      |> put_req_header("content-type", "application/octet-stream")
      |> put(path.(0), "replacement")

    assert conn.status == 403

    stranger = Refmd.AccountsFixtures.bound_user_fixture(:crypto.strong_rand_bytes(16))
    assert authed(stranger) |> get(path.(0)) |> Map.fetch!(:status) == 403
  end
end
