defmodule RefmdWeb.PublicationControllerTest do
  use RefmdWeb.ChannelCase, async: false

  import Phoenix.ConnTest

  alias Refmd.Sync.Scopes

  @endpoint RefmdWeb.Endpoint

  setup do
    scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()
    owner = Base.decode64!(scenario["owner"])

    # The share link step brings the authorization state that the fixture's
    # signed requests refer to.
    for index <- [0, 1, 2, 3, 4, 5, 9] do
      step = Enum.at(scenario["steps"], index)
      kind = String.to_existing_atom(step["scope"])
      id = Base.decode64!(step["id"])
      principal = if kind == :account, do: id, else: owner
      assert {:ok, _} = Scopes.submit(kind, id, Base.decode64!(step["submission"]), principal)
    end

    requests = scenario["requests"]
    Application.put_env(:refmd, :clock, requests["created"])
    on_exit(fn -> Application.delete_env(:refmd, :clock) end)

    %{
      requests: requests,
      owner: Refmd.AccountsFixtures.bound_user_fixture(owner),
      member: Refmd.AccountsFixtures.bound_user_fixture(Base.decode64!(scenario["member"]))
    }
  end

  defp authed(user) do
    build_conn() |> Plug.Test.init_test_session(%{}) |> RefmdWeb.Session.sign_in(user)
  end

  test "documents are published and withdrawn under signed requests", context do
    %{owner: owner, member: member, requests: requests} = context
    markdown = Base.decode64!(requests["markdown"])

    params = %{
      "request" => requests["owner_publish"],
      "title" => "Notes <b>",
      "markdown" => markdown
    }

    # The editor role does not hold publish.
    assert %{"error" => "forbidden"} =
             authed(member)
             |> post("/api/publications", %{params | "request" => requests["member_publish"]})
             |> json_response(403)

    # The request names the hash of the Markdown it publishes.
    assert authed(owner)
           |> post("/api/publications", %{params | "markdown" => "# Other\n"})
           |> json_response(400)

    %{"slug" => slug, "url" => url} =
      authed(owner) |> post("/api/publications", params) |> json_response(200)

    assert String.ends_with?(url, "/p/" <> slug)

    page = build_conn() |> get("/p/" <> slug)
    assert page.status == 200
    assert page.resp_body =~ "<h1>Published</h1>"
    assert page.resp_body =~ "Notes &lt;b&gt;"
    assert [csp] = Plug.Conn.get_resp_header(page, "content-security-policy")
    assert csp =~ "default-src 'none'"

    # A request is accepted once.
    assert %{"error" => "replayed"} =
             authed(owner) |> post("/api/publications", params) |> json_response(403)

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

    assert authed(owner)
           |> post("/api/publications/withdraw", %{"request" => requests["owner_withdraw"]})
           |> response(204)

    missing = build_conn() |> get("/p/" <> slug)
    assert missing.status == 404
    assert missing.resp_body =~ ~r/<html lang="[a-z]+">/
    assert missing.resp_body =~ "This page is not published."
  end
end
