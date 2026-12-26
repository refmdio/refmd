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

    encode = &(&1 |> Base.decode64!() |> Base.url_encode64(padding: false))

    %{
      requests: requests,
      status: %{
        "workspace" => encode.(scenario["workspace"]),
        "resource" => encode.(scenario["resource"])
      },
      owner: Refmd.AccountsFixtures.bound_user_fixture(owner),
      member: Refmd.AccountsFixtures.bound_user_fixture(Base.decode64!(scenario["member"]))
    }
  end

  defp authed(user) do
    build_conn() |> Plug.Test.init_test_session(%{}) |> RefmdWeb.Session.sign_in(user)
  end

  test "documents are published and withdrawn under signed requests", context do
    %{owner: owner, member: member, requests: requests, status: status} = context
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

    # Not published yet: members and others alike get 404 for its status.
    assert authed(member) |> post("/api/publications/status", status) |> json_response(404)

    %{"slug" => slug, "url" => url} =
      authed(owner)
      |> post(
        "/api/publications",
        Map.merge(params, %{
          "listed" => true,
          "language" => "ja",
          "theme" => %{
            "mode" => "dark",
            "name" => "Catppuccin",
            "dark" => %{
              "bg" => "#1e1e2e",
              "fg" => "#cdd6f4",
              "accent" => "#89b4fa",
              "border" => "red; } body { display:none"
            },
            "font_sans" => "IBM Plex Sans",
            "font_mono" => "Bad;Font"
          }
        })
      )
      |> json_response(200)

    assert String.ends_with?(url, "/p/" <> slug)

    page = build_conn() |> get("/p/" <> slug)
    assert page.status == 200
    assert page.resp_body =~ ~s(<h1 id="published">Published)
    assert page.resp_body =~ "Notes &lt;b&gt;"
    assert page.resp_body =~ ~s(<html lang="ja">)
    assert page.resp_body =~ ~s(property="og:title" content="Notes &lt;b&gt;")
    assert page.resp_body =~ ~s(property="og:site_name" content="RefMD")
    assert page.resp_body =~ ~s(property="og:locale" content="ja_JP")
    assert page.resp_body =~ ~s(property="og:image" content="#{url}/og.png?v=)
    assert page.resp_body =~ ~s(property="og:image:type" content="image/png")
    assert page.resp_body =~ ~s(property="og:image:width" content="1200")
    assert page.resp_body =~ ~s(property="og:image:height" content="630")
    assert page.resp_body =~ ~s(name="twitter:card" content="summary_large_image")
    assert page.resp_body =~ ~s(name="twitter:image" content="#{url}/og.png?v=)
    assert page.resp_body =~ ~s(<link rel="canonical" href="#{url}">)
    assert page.resp_body =~ ~s(property="article:modified_time")
    assert page.resp_body =~ "--bg: #1e1e2e;"
    assert page.resp_body =~ "--accent: #89b4fa;"
    assert page.resp_body =~ "color-scheme: dark;"
    assert page.resp_body =~ ~s("IBM Plex Sans")
    refute page.resp_body =~ "display:none"
    refute page.resp_body =~ "Bad;Font"
    assert [csp] = Plug.Conn.get_resp_header(page, "content-security-policy")
    assert csp =~ "default-src 'none'"
    assert csp =~ "img-src data: https:"

    # The publisher allowed search engines to list it.
    assert Plug.Conn.get_resp_header(page, "x-robots-tag") == []
    refute page.resp_body =~ ~s(name="robots")

    # The dynamically rendered 1200x630 Open Graph PNG card is served with ETag caching.
    og = build_conn() |> get("/p/" <> slug <> "/og.png")
    assert og.status == 200
    assert Plug.Conn.get_resp_header(og, "content-type") == ["image/png"]
    assert Plug.Conn.get_resp_header(og, "x-robots-tag") == []
    assert [etag] = Plug.Conn.get_resp_header(og, "etag")

    assert <<137, 80, 78, 71, 13, 10, 26, 10, _len::32, "IHDR", 1200::32, 630::32, _::binary>> =
             og.resp_body

    og_cached =
      build_conn()
      |> Plug.Conn.put_req_header("if-none-match", etag)
      |> get("/p/" <> slug <> "/og.png")

    assert og_cached.status == 304
    assert og_cached.resp_body == ""

    # Members of the workspace see the publication; others get 404, as for
    # documents that aren't published.
    assert %{"url" => ^url, "listed" => true} =
             authed(member) |> post("/api/publications/status", status) |> json_response(200)

    stranger = Refmd.AccountsFixtures.bound_user_fixture(:crypto.strong_rand_bytes(16))
    assert authed(stranger) |> post("/api/publications/status", status) |> json_response(404)

    assert authed(member)
           |> post("/api/publications/status", %{
             status
             | "resource" => Base.url_encode64(:crypto.strong_rand_bytes(16), padding: false)
           })
           |> json_response(404)

    # A request is accepted once.
    assert %{"error" => "replayed"} =
             authed(owner) |> post("/api/publications", params) |> json_response(403)

    # Republishing (here the same signed text, once its replay record is
    # gone) keeps the address and replaces the choices: not listed by
    # default, and without a well-formed language, "und".
    Refmd.Repo.delete_all("server_requests")

    assert %{"slug" => ^slug} =
             authed(owner)
             |> post("/api/publications", Map.put(params, "language", "<script>"))
             |> json_response(200)

    page = build_conn() |> get("/p/" <> slug)
    assert Plug.Conn.get_resp_header(page, "x-robots-tag") == ["noindex, nofollow"]
    assert page.resp_body =~ ~s(<meta name="robots" content="noindex, nofollow">)
    assert page.resp_body =~ ~s(<html lang="und">)

    og_unlisted = build_conn() |> get("/p/" <> slug <> "/og.png")
    assert og_unlisted.status == 200
    assert Plug.Conn.get_resp_header(og_unlisted, "x-robots-tag") == ["noindex, nofollow"]

    assert %{"listed" => false} =
             authed(member) |> post("/api/publications/status", status) |> json_response(200)

    # With a separate origin configured, pages are served only there.
    Application.put_env(:refmd, :publication_url, "https://pages.example.com")

    try do
      assert build_conn() |> get("/p/" <> slug) |> response(404)
      assert build_conn() |> get("/p/" <> slug <> "/og.png") |> response(404)

      assert build_conn()
             |> Map.put(:host, "pages.example.com")
             |> get("/p/" <> slug)
             |> response(200)

      assert build_conn()
             |> Map.put(:host, "pages.example.com")
             |> get("/p/" <> slug <> "/og.png")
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
    assert build_conn() |> get("/p/" <> slug <> "/og.png") |> response(404)
  end

  test "OG card renders Japanese title and description into a valid 1200x630 PNG" do
    publication = %{
      slug: "jp-test",
      title: "エンドツーエンド暗号化Markdownワークスペースの設計メモと運用ガイド",
      description: "日本語のタイトルと本文抜粋が折り返されて綺麗にOGP画像へ描画されることを確認します。",
      theme: %{"mode" => "light", "light" => %{"accent" => "#2563eb"}},
      updated_at: ~U[2026-12-12 05:00:00Z]
    }

    assert {:ok, png} =
             RefmdWeb.Views.Publication.OG.render_png(
               publication,
               "https://pages.example.com/p/jp-test"
             )

    assert <<137, 80, 78, 71, 13, 10, 26, 10, _len::32, "IHDR", 1200::32, 630::32, _::binary>> =
             png

    assert byte_size(png) > 5_000
  end

  test "published Markdown keeps PNG images and drops SVG ones" do
    # Clients therefore draw diagrams and SVG images as PNG before publishing.
    {html, _description, _toc} =
      Refmd.Renderer.render_publication(
        "![mermaid: graph TD](data:image/png;base64,iVBORw0KGgo=)\n\n![x](data:image/svg+xml;base64,PHN2Zy8+)"
      )

    assert html =~ ~s(<img src="data:image/png;base64,iVBORw0KGgo=" alt="mermaid: graph TD")
    refute html =~ "image/svg+xml"
  end
end
