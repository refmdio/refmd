defmodule Refmd.PublishingTest do
  use RefmdWeb.ConnCase, async: false

  alias Refmd.Publishing

  test "serves site index, RSS feeds, sitemap.xml, accessible HTML landmarks, and blocks site_slug hijacking",
       %{conn: conn} do
    ws = :crypto.strong_rand_bytes(16)
    r1 = :crypto.strong_rand_bytes(16)
    r2 = :crypto.strong_rand_bytes(16)

    {:ok, pub1} =
      Publishing.upsert(%{
        slug: "launch-notes",
        site_slug: "engineering-blog",
        workspace: ws,
        resource: r1,
        title: "Launch Notes",
        html: "<h1>Launch Notes</h1><p>Hello world</p>",
        description: "Release summary",
        listed: true,
        language: "en"
      })

    {:ok, _pub2} =
      Publishing.upsert(%{
        slug: "architecture-guide",
        site_slug: "engineering-blog",
        workspace: ws,
        resource: r2,
        title: "Architecture Guide",
        html: "<h1>Architecture</h1><p>Details</p>",
        description: "System design",
        listed: true,
        language: "en"
      })

    html = conn |> get("/p/#{pub1.slug}") |> response(200)
    assert html =~ ~s(class="skip-link" href="#main-content")
    assert html =~ ~s(<main id="main-content" class="doc-main" tabindex="-1">)
    assert html =~ ":focus-visible"
    assert html =~ ~s(application/rss+xml)

    site_html = conn |> get("/p/site/engineering-blog") |> response(200)
    assert site_html =~ "Launch Notes"
    assert site_html =~ "Architecture Guide"
    assert site_html =~ "/p/site/engineering-blog/feed.xml"

    site_rss = conn |> get("/p/site/engineering-blog/feed.xml") |> response(200)
    assert site_rss =~ "<rss version=\"2.0\">"
    assert site_rss =~ "<title>Launch Notes</title>"
    assert site_rss =~ "<title>Architecture Guide</title>"

    page_rss = conn |> get("/p/#{pub1.slug}/feed.xml") |> response(200)
    assert page_rss =~ "<rss version=\"2.0\">"
    assert page_rss =~ "Launch Notes"

    sitemap = conn |> get("/sitemap.xml") |> response(200)
    assert sitemap =~ "/p/launch-notes"
    assert sitemap =~ "/p/architecture-guide"
    assert sitemap =~ "/p/site/engineering-blog"

    other_ws = :crypto.strong_rand_bytes(16)
    r3 = :crypto.strong_rand_bytes(16)

    assert {:error, :slug_taken} =
             Publishing.upsert(%{
               slug: "hijack-attempt",
               site_slug: "engineering-blog",
               workspace: other_ws,
               resource: r3,
               title: "Hijack",
               html: "<p>Hijack</p>",
               listed: true
             })
  end

  test "enforces slug length, reserved slug, and title/markdown byte size boundaries" do
    assert Publishing.valid_slug?("a")
    assert Publishing.valid_slug?(String.duplicate("a", 64))
    refute Publishing.valid_slug?(String.duplicate("a", 65))
    refute Publishing.valid_slug?("")
    refute Publishing.valid_slug?("-leading")
    refute Publishing.valid_slug?("trailing-")
    refute Publishing.valid_slug?("INVALID_SLUG!")
    refute Publishing.valid_slug?(123)

    for reserved <- ~w(site feed.xml og.png sitemap.xml) do
      refute Publishing.valid_slug?(reserved)
    end

    # Title at 1024 bytes enters ServerRequests.accept (returning :invalid on dummy request),
    # whereas 1025 bytes is rejected immediately at the guard with {:error, :too_large}.
    assert {:error, _reason} =
             Publishing.publish(<<1, 2, 3>>, String.duplicate("t", 1024), "# ok")

    refute Publishing.publish(<<1, 2, 3>>, String.duplicate("t", 1024), "# ok") ==
             {:error, :too_large}

    assert {:error, :too_large} =
             Publishing.publish(<<1, 2, 3>>, String.duplicate("t", 1025), "# ok")
  end

  test "sanitizes theme tokens, enforces BCP 47 language tags, robots headers, OG ETag 304, and publication_url origin isolation" do
    prev_pub_url = Application.get_env(:refmd, :publication_url)

    on_exit(fn ->
      if prev_pub_url,
        do: Application.put_env(:refmd, :publication_url, prev_pub_url),
        else: Application.delete_env(:refmd, :publication_url)
    end)

    # Theme token sanitization & CSS-injection prevention
    assert Publishing.sanitize_theme(nil) == nil
    assert Publishing.sanitize_theme(%{"mode" => "system", "light" => %{}}) == nil

    sanitized =
      Publishing.sanitize_theme(%{
        "mode" => "dark",
        "name" => "  Nordic  ",
        "font_sans" => "IBM Plex Sans",
        "font_mono" => "url(https://evil.example/font); color: red",
        "light" => %{"bg" => "#ffffff", "fg" => "javascript:alert(1)", "unknown" => "#000000"},
        "dark" => %{"bg" => "#112233ff", "accent" => "#445566"}
      })

    assert sanitized == %{
             "mode" => "dark",
             "name" => "Nordic",
             "font_sans" => "IBM Plex Sans",
             "light" => %{"bg" => "#ffffff"},
             "dark" => %{"bg" => "#112233ff", "accent" => "#445566"}
           }

    # Font & name length 64 vs 65 boundaries
    assert Publishing.sanitize_theme(%{
             "mode" => "light",
             "name" => String.duplicate("a", 65),
             "font_sans" => String.duplicate("F", 65)
           }) ==
             %{"mode" => "light"}

    # BCP 47 language boundaries (<= 35 bytes, valid subtags)
    assert Publishing.language("ja-JP") == "ja-JP"
    assert Publishing.language("en") == "en"
    assert Publishing.language("invalid_tag!") == nil
    assert Publishing.language(String.duplicate("a", 36)) == nil
    assert Publishing.language(nil) == nil

    # Unlisted standalone & site publications carry x-robots-tag: noindex, nofollow
    ws = :crypto.strong_rand_bytes(16)

    {:ok, standalone} =
      Publishing.upsert(%{
        slug: "private-draft",
        site_slug: nil,
        workspace: ws,
        resource: :crypto.strong_rand_bytes(16),
        title: "Private Draft",
        html: "<p>Secret</p>",
        listed: false,
        language: "ja"
      })

    {:ok, unlisted_site_doc} =
      Publishing.upsert(%{
        slug: "internal-note",
        site_slug: "internal-handbook",
        workspace: ws,
        resource: :crypto.strong_rand_bytes(16),
        title: "Internal Note",
        html: "<p>Handbook</p>",
        listed: false
      })

    # Standalone feed (site_slug == nil) and unlisted site index/feed
    standalone_feed = build_conn() |> get("/p/#{standalone.slug}/feed.xml")
    assert standalone_feed.status == 200
    assert get_resp_header(standalone_feed, "x-robots-tag") == ["noindex, nofollow"]

    unlisted_site_resp = build_conn() |> get("/p/site/internal-handbook")
    assert unlisted_site_resp.status == 200
    assert get_resp_header(unlisted_site_resp, "x-robots-tag") == ["noindex, nofollow"]

    unlisted_site_feed = build_conn() |> get("/p/site/internal-handbook/feed.xml")
    assert unlisted_site_feed.status == 200
    assert get_resp_header(unlisted_site_feed, "x-robots-tag") == ["noindex, nofollow"]

    # Open Graph PNG card + ETag 304 conditional GET
    og_conn = build_conn() |> get("/p/#{unlisted_site_doc.slug}/og.png")
    assert og_conn.status == 200
    [etag] = get_resp_header(og_conn, "etag")
    assert get_resp_header(og_conn, "x-robots-tag") == ["noindex, nofollow"]

    assert build_conn()
           |> put_req_header("if-none-match", "W/" <> etag)
           |> get("/p/#{unlisted_site_doc.slug}/og.png")
           |> response(304) == ""

    # 404 on unknown slugs / sites
    assert build_conn() |> get("/p/nonexistent-slug") |> response(404)
    assert build_conn() |> get("/p/nonexistent-slug/feed.xml") |> response(404)
    assert build_conn() |> get("/p/nonexistent-slug/og.png") |> response(404)
    assert build_conn() |> get("/p/site/nonexistent-site") |> response(404)
    assert build_conn() |> get("/p/site/nonexistent-site/feed.xml") |> response(404)

    # Separate publication_url origin isolation: main app host refuses to serve published content
    Application.put_env(:refmd, :publication_url, "https://pages.separate.example")
    assert build_conn() |> get("/p/#{standalone.slug}") |> response(404)
    assert build_conn() |> get("/p/site/internal-handbook") |> response(404)
    assert build_conn() |> get("/p/#{standalone.slug}/feed.xml") |> response(404)
    assert build_conn() |> get("/p/site/internal-handbook/feed.xml") |> response(404)
    assert build_conn() |> get("/sitemap.xml") |> response(404)
    assert build_conn() |> get("/p/#{standalone.slug}/og.png") |> response(404)
    Application.delete_env(:refmd, :publication_url)

    # Authenticated PublicationController API validation & authorization boundaries
    user = Refmd.AccountsFixtures.bound_user_fixture(:crypto.strong_rand_bytes(16))

    authed = fn ->
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{})
      |> RefmdWeb.Session.sign_in(user)
      |> put_req_header("sec-fetch-site", "same-origin")
      |> put_req_header("accept", "application/json")
    end

    assert authed.() |> post("/api/publications", %{}) |> json_response(400)

    assert authed.()
           |> post("/api/publications", %{
             "request" => Base.encode64(<<1, 2, 3>>),
             "title" => String.duplicate("t", 1025),
             "markdown" => "hi"
           })
           |> json_response(413)

    assert authed.() |> post("/api/publications/status", %{}) |> json_response(400)
    assert authed.() |> post("/api/publications/withdraw", %{}) |> json_response(400)
    assert authed.() |> get("/api/workspaces/not-base64/publications") |> json_response(400)

    ws64 = Base.url_encode64(ws, padding: false)
    assert authed.() |> get("/api/workspaces/#{ws64}/publications") |> json_response(403)

    assert :ok = Publishing.delete_resource(ws, standalone.resource)
    assert {:ok, nil} = Publishing.get(standalone.slug)
    assert :ok = Publishing.delete_workspace(ws)
    assert Publishing.list_site("internal-handbook") == []
  end
end
