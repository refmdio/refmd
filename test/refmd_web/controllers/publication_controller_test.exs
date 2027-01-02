defmodule RefmdWeb.PublicationControllerTest do
  use RefmdWeb.ChannelCase, async: false

  import Phoenix.ConnTest

  alias Refmd.Sync.Scopes

  @endpoint RefmdWeb.Endpoint

  setup do
    scenario = Refmd.ScenarioFixtures.sync_scenario()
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

  test "covers Publishing sanitization, custom slugs, OG ETag/304, site/feed/sitemap routes, and API 400/404s",
       %{owner: owner, requests: requests, status: status} do
    alias Refmd.Publishing
    alias RefmdWeb.Views.Publication.OG

    big_title = String.duplicate("a", 1025)
    assert {:error, :too_large} = Publishing.publish(<<1>>, big_title, "hi")
    assert {:error, :invalid} = Publishing.withdraw(<<1, 2, 3>>)

    assert Publishing.sanitize_theme(nil) == nil
    assert Publishing.sanitize_theme(%{"mode" => "system"}) == nil

    sanitized =
      Publishing.sanitize_theme(%{
        "mode" => "dark",
        "name" => "  Midnight  ",
        "font_sans" => "IBM Plex Sans",
        "font_mono" => "Bad;Font!",
        "dark" => %{"bg" => "#0b0f19", "fg" => "not-a-hex"},
        "light" => %{"accent" => "#112233ff"}
      })

    assert sanitized["mode"] == "dark"
    assert sanitized["name"] == "Midnight"
    assert sanitized["font_sans"] == "IBM Plex Sans"
    refute Map.has_key?(sanitized, "font_mono")
    assert sanitized["dark"] == %{"bg" => "#0b0f19"}
    assert sanitized["light"] == %{"accent" => "#112233ff"}

    assert Publishing.language("en-US") == "en-US"
    assert Publishing.language("ja") == "ja"
    assert Publishing.language("not valid!") == nil
    assert Publishing.language(String.duplicate("a", 40)) == nil
    assert Publishing.language(nil) == nil

    refute Publishing.valid_slug?(nil)
    refute Publishing.valid_slug?("site")
    assert Publishing.valid_slug?("good-slug-1")

    assert OG.dimensions() == {1200, 630}

    ws64 = status["workspace"]
    res64 = status["resource"]
    workspace = Base.url_decode64!(ws64, padding: false)
    resource = Base.url_decode64!(res64, padding: false)

    # API error paths
    assert authed(owner) |> post("/api/publications", %{}) |> json_response(400)
    assert authed(owner) |> post("/api/publications/withdraw", %{}) |> json_response(400)
    assert authed(owner) |> post("/api/publications/status", %{}) |> json_response(400)

    assert authed(owner)
           |> post("/api/publications/status", %{"workspace" => ws64, "resource" => res64})
           |> json_response(404)

    assert authed(owner)
           |> get("/api/workspaces/#{ws64}/publications")
           |> json_response(200) == %{"publications" => []}

    assert authed(owner) |> get("/api/workspaces/bad-ws/publications") |> json_response(400)

    slug = "pub-slug-#{System.unique_integer([:positive])}"
    site_slug = "pub-site-#{System.unique_integer([:positive])}"

    assert {:ok, pub} =
             Publishing.upsert(%{
               slug: slug,
               site_slug: site_slug,
               workspace: workspace,
               resource: resource,
               title:
                 "日本語の非常に長いタイトル <script> & \"quotes\" 'test' for wrapping across multiple lines",
               html: "<h1>Hello</h1><p>Body</p>",
               listed: true,
               language: "ja",
               theme: sanitized,
               description:
                 "A long description with 日本語 and symbols <tag> & more words to verify multi-line OG card wrapping behavior cleanly.",
               toc: [%{"level" => 1, "id" => "hello", "text" => "Hello"}]
             })

    etag = OG.etag(pub, "https://refmd.io")
    assert String.starts_with?(etag, "\"og-")
    assert OG.etag(%{pub | updated_at: nil}, "not-a-url") != etag
    assert {:ok, <<137, 80, 78, 71, _::binary>>} = OG.render_png(pub, "https://refmd.io")

    assert {:ok, <<137, 80, 78, 71, _::binary>>} =
             OG.render_png(%{pub | title: "", description: nil, theme: nil, updated_at: nil}, "")

    assert {:ok, fetched} = Publishing.get(pub.slug)
    assert fetched.slug == pub.slug
    assert {:ok, nil} = Publishing.get("nonexistent-slug-xyz")
    assert {:ok, _} = Publishing.status(workspace, resource, owner.account_id)

    assert {:error, :not_found} =
             Publishing.status(workspace, resource, :crypto.strong_rand_bytes(16))

    assert {:ok, [_]} = Publishing.list_workspace(workspace, owner.account_id)

    assert {:error, :forbidden} =
             Publishing.list_workspace(workspace, :crypto.strong_rand_bytes(16))

    assert [_] = Publishing.list_site(site_slug)
    assert Enum.any?(Publishing.list_listed(), &(&1.slug == slug))

    # Public routes + 304 ETag + 404s
    assert build_conn() |> get("/p/#{slug}") |> html_response(200) =~ "Hello"
    assert build_conn() |> get("/p/does-not-exist-xyz") |> response(404)

    og_conn = build_conn() |> get("/p/#{slug}/og.png")
    assert og_conn.status == 200
    assert [resp_etag] = Plug.Conn.get_resp_header(og_conn, "etag")

    og_304 =
      build_conn()
      |> Plug.Conn.put_req_header("if-none-match", resp_etag)
      |> get("/p/#{slug}/og.png")

    assert og_304.status == 304
    assert build_conn() |> get("/p/does-not-exist-xyz/og.png") |> response(404)

    assert build_conn() |> get("/p/#{slug}/feed.xml") |> response(200) =~ "<rss"
    assert build_conn() |> get("/p/does-not-exist-xyz/feed.xml") |> response(404)
    assert build_conn() |> get("/p/site/#{site_slug}") |> html_response(200) =~ slug
    assert build_conn() |> get("/p/site/no-such-site-xyz") |> response(404)
    assert build_conn() |> get("/p/site/#{site_slug}/feed.xml") |> response(200) =~ "<rss"
    assert build_conn() |> get("/p/site/no-such-site-xyz/feed.xml") |> response(404)
    assert build_conn() |> get("/sitemap.xml") |> response(200) =~ slug

    # Custom slug & replay check
    pub_req = Base.decode64!(requests["owner_publish"])
    pub_md = Base.decode64!(requests["markdown"])

    assert {:ok, "my-custom-slug"} =
             Publishing.publish(pub_req, "Title", pub_md,
               slug: "my-custom-slug",
               site_slug: "my-site-slug"
             )

    assert {:error, :replayed} = Publishing.publish(pub_req, "Updated", pub_md, slug: "")

    assert :ok = Publishing.delete_resource(workspace, resource)
    assert {:ok, nil} = Publishing.get("my-custom-slug")
    assert :ok = Publishing.delete_workspace(workspace)
  end

  test "renders Publication.HTML with multi-item TOC, NaiveDateTime/nil timestamps, locale variants, and rejects invalid/taken slugs",
       %{owner: owner, requests: requests, status: status} do
    alias Refmd.Publishing
    alias RefmdWeb.Views.Publication.HTML

    workspace = Base.url_decode64!(status["workspace"], padding: false)
    resource = Base.url_decode64!(status["resource"], padding: false)
    other_ws = :crypto.strong_rand_bytes(16)
    other_res = :crypto.strong_rand_bytes(16)

    pub_base = %{
      slug: "toc-doc",
      site_slug: nil,
      title: "Architecture Guide",
      html: "<p>Intro paragraph</p><h2 id=\"s1\">One</h2><h2 id=\"s2\">Two</h2>",
      description: "Guide description",
      listed: true,
      language: "en-US",
      theme: %{"mode" => "invalid-mode"},
      toc: [
        %{"level" => 2, "id" => "s1", "text" => "One"},
        %{"level" => 2, "id" => "s2", "text" => "Two"}
      ],
      updated_at: ~N[2026-12-12 05:00:00]
    }

    html_toc = HTML.page(pub_base, "https://refmd.io/p/toc-doc")
    assert html_toc =~ ~s(<h1 class="doc-title">Architecture Guide</h1>)
    assert html_toc =~ ~s(class="toc-sidebar")
    assert html_toc =~ ~s(class="toc-list")
    assert html_toc =~ ~s(property="og:locale" content="en_US")
    assert html_toc =~ "/og.png?v="

    html_nil =
      HTML.page(
        %{pub_base | updated_at: nil, language: "fr", toc: nil},
        "https://refmd.io/p/toc-doc"
      )

    assert html_nil =~ ~s(property="og:locale" content="fr_FR")
    assert html_nil =~ ~s(property="og:image" content="https://refmd.io/p/toc-doc/og.png")

    html_zh = HTML.page(%{pub_base | language: "zh-CN"}, "https://refmd.io/p/toc-doc")
    assert html_zh =~ ~s(property="og:locale" content="zh_CN")

    html_other = HTML.page(%{pub_base | language: "es"}, "https://refmd.io/p/toc-doc")
    assert html_other =~ ~s(property="og:locale" content="es")

    rss_nil =
      HTML.rss_feed(
        "Feed",
        "https://refmd.io/p/toc-doc/feed.xml",
        [%{pub_base | updated_at: nil}],
        "https://refmd.io"
      )

    assert rss_nil =~ "<rss"
    assert HTML.sitemap_xml([%{pub_base | updated_at: nil}], "https://refmd.io") =~ "<urlset"

    # Publishing slug/site_slug conflict & invalid slug guards
    slug = "unique-slug-#{System.unique_integer([:positive])}"
    site = "unique-site-#{System.unique_integer([:positive])}"

    assert {:ok, _} =
             Publishing.upsert(%{
               slug: slug,
               site_slug: site,
               workspace: workspace,
               resource: resource,
               title: "Doc 1",
               html: "<p>1</p>"
             })

    assert {:error, %Ecto.Changeset{errors: [slug: _]}} =
             Publishing.upsert(%{
               slug: slug,
               workspace: other_ws,
               resource: other_res,
               title: "Doc 2",
               html: "<p>2</p>"
             })

    pub_req = Base.decode64!(requests["owner_publish"])
    pub_md = Base.decode64!(requests["markdown"])

    assert {:error, :invalid_slug} =
             Publishing.publish(pub_req, "Doc 2", pub_md, slug: "BAD SLUG!")

    Refmd.Repo.delete_all("server_requests")

    assert {:error, :invalid_slug} =
             Publishing.publish(pub_req, "Doc 2", pub_md,
               slug: "valid-slug-#{System.unique_integer([:positive])}",
               site_slug: "BAD SITE!"
             )

    assert {:error, :not_found} =
             Publishing.status(other_ws, other_res, owner.account_id)
  end
end
