defmodule RefmdWeb.OpsPublishingAndRelayTest do
  use RefmdWeb.ConnCase, async: false

  alias Refmd.Accounts.Config, as: AccountsConfig
  alias Refmd.Federation.Blocklist
  alias Refmd.Federation.Config, as: FedConfig
  alias Refmd.{Publishing, Push, RateLimit}

  defp authed_api(conn, user) do
    conn
    |> Plug.Test.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
    |> put_req_header("x-requested-with", "RefMD")
  end

  describe "publications: custom slugs, folder/site index, RSS, sitemap, and HTML a11y" do
    test "serves site index, RSS feeds, sitemap.xml, and accessible HTML landmarks", %{conn: conn} do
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

      assert Publishing.valid_slug?("launch-notes")
      refute Publishing.valid_slug?("site")
      refute Publishing.valid_slug?("INVALID_SLUG!")

      # Single page HTML contains a11y skip link, main landmark, focus-visible CSS, and RSS link.
      html = conn |> get("/p/#{pub1.slug}") |> response(200)
      assert html =~ ~s(class="skip-link" href="#main-content")
      assert html =~ ~s(<main id="main-content" class="doc-main" tabindex="-1">)
      assert html =~ ":focus-visible"
      assert html =~ ~s(application/rss+xml)

      # Folder/site index page lists both pages.
      site_html = conn |> get("/p/site/engineering-blog") |> response(200)
      assert site_html =~ "Launch Notes"
      assert site_html =~ "Architecture Guide"
      assert site_html =~ "/p/site/engineering-blog/feed.xml"

      # Site RSS feed & single-page RSS feed.
      site_rss = conn |> get("/p/site/engineering-blog/feed.xml") |> response(200)
      assert site_rss =~ "<rss version=\"2.0\">"
      assert site_rss =~ "<title>Launch Notes</title>"
      assert site_rss =~ "<title>Architecture Guide</title>"

      page_rss = conn |> get("/p/#{pub1.slug}/feed.xml") |> response(200)
      assert page_rss =~ "<rss version=\"2.0\">"
      assert page_rss =~ "Launch Notes"

      # Sitemap lists both pages and the site index.
      sitemap = conn |> get("/sitemap.xml") |> response(200)
      assert sitemap =~ "/p/launch-notes"
      assert sitemap =~ "/p/architecture-guide"
      assert sitemap =~ "/p/site/engineering-blog"

      # Another workspace cannot hijack an existing site_slug.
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
  end

  describe "server ops: Prometheus /metrics, Postgres rate limit, multi-OIDC, dynamic federation blocklist" do
    test "Prometheus /metrics requires loopback or matching bearer token", %{conn: conn} do
      body = conn |> get("/metrics") |> response(200)
      assert body =~ "refmd_vm_memory_bytes"
      assert body =~ "refmd_vm_processes"

      # Rejects proxied requests with X-Forwarded-For when no token is configured.
      assert conn
             |> put_req_header("x-forwarded-for", "203.0.113.5")
             |> get("/metrics")
             |> response(404)

      Application.put_env(:refmd, :metrics_token, "secret-scrape-token")
      on_exit(fn -> Application.delete_env(:refmd, :metrics_token) end)

      assert conn |> get("/metrics") |> response(404)

      authed_body =
        conn
        |> put_req_header("authorization", "Bearer secret-scrape-token")
        |> get("/metrics")
        |> response(200)

      assert authed_body =~ "refmd_vm_memory_bytes"
    end

    test "Postgres distributed rate limit enforces window limits atomically" do
      Application.put_env(:refmd, RateLimit, backend: :postgres)
      on_exit(fn -> Application.delete_env(:refmd, RateLimit) end)

      key = "test:pg_rl:#{System.unique_integer([:positive])}"
      assert {:allow, 1} = RateLimit.hit(key, 60_000, 2)
      assert {:allow, 2} = RateLimit.hit(key, 60_000, 2)
      assert {:deny, retry_ms} = RateLimit.hit(key, 60_000, 2)
      assert retry_ms > 0
      assert :ok = RateLimit.prune_postgres()
    end

    test "multiple OIDC providers are discovered and looked up by slug" do
      prev_accounts = Application.get_env(:refmd, Refmd.Accounts)
      prev_providers = Application.get_env(:refmd, :oidc_providers)

      on_exit(fn ->
        if prev_accounts,
          do: Application.put_env(:refmd, Refmd.Accounts, prev_accounts),
          else: Application.delete_env(:refmd, Refmd.Accounts)

        if prev_providers,
          do: Application.put_env(:refmd, :oidc_providers, prev_providers),
          else: Application.delete_env(:refmd, :oidc_providers)
      end)

      Application.put_env(:refmd, Refmd.Accounts, login_methods: [:password, :oidc])

      Application.put_env(:refmd, :oidc_providers, %{
        "okta" => %{
          "client_id" => "cid-okta",
          "client_secret" => "sec-okta",
          "base_url" => "https://example.okta.com",
          "redirect_uri" => "https://app.refmd.io/auth/user/okta/callback",
          "name" => "Okta SSO"
        },
        "google" => %{
          "client_id" => "cid-g",
          "client_secret" => "sec-g",
          "base_url" => "https://accounts.google.com",
          "redirect_uri" => "https://app.refmd.io/auth/user/google/callback"
        }
      })

      assert AccountsConfig.enabled?(:oidc)
      assert %{name: "Okta SSO"} = AccountsConfig.oidc_config("okta")
      assert %{base_url: "https://accounts.google.com"} = AccountsConfig.oidc_config("google")

      enabled = AccountsConfig.enabled_oidc_providers()
      assert Enum.any?(enabled, &(&1.id == "okta" and &1.name == "Okta SSO"))
      assert Enum.any?(enabled, &(&1.id == "google" and &1.icon == :google))
    end

    test "dynamic federation blocklist merges into denylist and works via Admin" do
      server = "abuse-#{System.unique_integer([:positive])}.example"
      assert FedConfig.peer_allowed?(server)

      assert 0 == Refmd.Admin.run(["federation", "block", server, "spam", "traffic"])
      assert server in FedConfig.denylist()
      refute FedConfig.peer_allowed?(server)

      assert Enum.any?(
               Blocklist.list(),
               &(&1.server_name == server and &1.reason == "spam traffic")
             )

      assert 0 == Refmd.Admin.run(["federation", "unblock", server])
      refute server in FedConfig.denylist()
      assert FedConfig.peer_allowed?(server)
    end
  end

  describe "web push and zero-knowledge relay policy" do
    test "web push subscription endpoints validate and store subscriptions", %{conn: conn} do
      user = Refmd.AccountsFixtures.user_fixture()

      resp =
        conn
        |> authed_api(user)
        |> get("/api/push/vapid-key")
        |> json_response(200)

      assert Map.has_key?(resp, "enabled")

      endpoint = "https://push.example.com/sub/#{System.unique_integer([:positive])}"

      assert %{"status" => "subscribed"} =
               conn
               |> authed_api(user)
               |> post("/api/push/subscriptions", %{
                 "endpoint" => endpoint,
                 "keys" => %{
                   "p256dh" => "BOr7_abcdefghijklmnopqrstuvwxyz1234567890",
                   "auth" => "auth_secret_1234"
                 }
               })
               |> json_response(201)

      assert Enum.any?(Push.list(user.id), &(&1.endpoint == endpoint))

      assert %{"status" => "unsubscribed"} =
               conn
               |> authed_api(user)
               |> delete("/api/push/subscriptions", %{"endpoint" => endpoint})
               |> json_response(200)

      refute Enum.any?(Push.list(user.id), &(&1.endpoint == endpoint))

      # Rejects private / cloud metadata IPs and non-string delete payloads cleanly.
      assert {:error, :invalid_subscription} =
               Push.subscribe(user.id, %{
                 "endpoint" => "https://169.254.169.254/latest/meta-data",
                 "keys" => %{
                   "p256dh" => "BOr7_abcdefghijklmnopqrstuvwxyz1234567890",
                   "auth" => "auth_secret_1234"
                 }
               })

      assert %{"error" => "missing_endpoint"} =
               conn
               |> authed_api(user)
               |> delete("/api/push/subscriptions", %{"endpoint" => 123})
               |> json_response(400)
    end

    test "no plaintext plugin HTTP proxy endpoint is exposed", %{conn: conn} do
      user = Refmd.AccountsFixtures.user_fixture()

      assert conn
             |> authed_api(user)
             |> post("/api/plugin-relay/fetch", %{
               "url" => "https://api.example.com/v1/items",
               "method" => "GET"
             })
             |> response(404)
    end
  end
end
