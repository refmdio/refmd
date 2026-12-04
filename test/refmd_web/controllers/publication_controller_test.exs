defmodule RefmdWeb.PublicationControllerTest do
  use RefmdWeb.ChannelCase, async: false

  import Phoenix.ConnTest

  alias Refmd.Sync.Scopes

  @endpoint RefmdWeb.Endpoint

  setup do
    scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()
    owner = Base.decode64!(scenario["owner"])

    for index <- [0, 1, 2, 3] do
      step = Enum.at(scenario["steps"], index)
      kind = String.to_existing_atom(step["scope"])
      id = Base.decode64!(step["id"])
      principal = if kind == :account, do: id, else: owner
      assert {:ok, _} = Scopes.submit(kind, id, Base.decode64!(step["submission"]), principal)
    end

    %{
      owner: Refmd.AccountsFixtures.bound_user_fixture(owner),
      member: Refmd.AccountsFixtures.bound_user_fixture(Base.decode64!(scenario["member"])),
      workspace: scenario["workspace"] |> Base.decode64!() |> Base.url_encode64(padding: false),
      resource: scenario["resource"] |> Base.decode64!() |> Base.url_encode64(padding: false)
    }
  end

  defp authed(user) do
    build_conn() |> Plug.Test.init_test_session(%{}) |> RefmdWeb.Session.sign_in(user)
  end

  test "members holding publish publish and withdraw documents", context do
    %{owner: owner, member: member, workspace: workspace, resource: resource} = context

    params = %{
      "workspace" => workspace,
      "resource" => resource,
      "title" => "Notes <b>",
      "markdown" => "# Hello\n\n<script>alert(1)</script>"
    }

    # The editor role does not hold publish.
    assert authed(member) |> post("/api/publications", params) |> json_response(403)

    %{"slug" => slug, "url" => url} =
      authed(owner) |> post("/api/publications", params) |> json_response(200)

    assert String.ends_with?(url, "/p/" <> slug)

    page = build_conn() |> get("/p/" <> slug)
    assert page.status == 200
    assert page.resp_body =~ "<h1>Hello</h1>"
    refute page.resp_body =~ "<script"
    assert page.resp_body =~ "Notes &lt;b&gt;"
    assert [csp] = Plug.Conn.get_resp_header(page, "content-security-policy")
    assert csp =~ "default-src 'none'"

    # Republishing keeps the address.
    %{"slug" => ^slug} =
      authed(owner)
      |> post("/api/publications", %{params | "markdown" => "# Changed"})
      |> json_response(200)

    # With a separate origin configured, pages are served only there.
    Application.put_env(:refmd, :publication_url, "https://pages.example.com")

    try do
      assert build_conn() |> get("/p/" <> slug) |> response(404)

      assert build_conn()
             |> Map.put(:host, "pages.example.com")
             |> get("/p/" <> slug)
             |> response(200)
    after
      Application.delete_env(:refmd, :publication_url)
    end

    assert authed(owner) |> delete("/api/publications/#{workspace}/#{resource}") |> response(204)
    assert build_conn() |> get("/p/" <> slug) |> response(404)
  end
end
