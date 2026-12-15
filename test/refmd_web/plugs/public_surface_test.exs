defmodule RefmdWeb.Plugs.PublicSurfaceTest do
  use RefmdWeb.ConnCase, async: false

  import Swoosh.TestAssertions
  import Refmd.AccountsFixtures

  alias Refmd.Accounts.EmailChange
  alias RefmdWeb.Plugs.{ApiCsrf, Health, HostGuard, TrustedProxy}

  setup do
    :ets.delete_all_objects(Refmd.RateLimit)
    :ok
  end

  defp sign_in_conn(conn, user) do
    conn
    |> Plug.Test.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
  end

  defp with_peer(conn, ip_tuple) do
    Plug.Test.put_peer_data(conn, %{address: ip_tuple, port: 54_321, ssl_cert: nil})
  end

  describe "TrustedProxy" do
    test "ignores forwarded headers from untrusted peers (fail-closed)" do
      previous = Application.get_env(:refmd, :trusted_proxies)
      Application.put_env(:refmd, :trusted_proxies, [])
      on_exit(fn -> restore_env(:trusted_proxies, previous) end)

      conn =
        Plug.Test.conn(:get, "/login")
        |> with_peer({203, 0, 113, 10})
        |> Map.put(:remote_ip, {203, 0, 113, 10})
        |> put_req_header("x-forwarded-proto", "https")
        |> put_req_header("x-forwarded-for", "198.51.100.1")
        |> TrustedProxy.call([])

      assert conn.scheme == :http
      assert conn.remote_ip == {203, 0, 113, 10}
      refute conn.private[:refmd_trusted_proxy]
    end

    test "rewrites scheme and right-most untrusted client IP for trusted IPv4-mapped IPv6 peers" do
      previous = Application.get_env(:refmd, :trusted_proxies)
      Application.put_env(:refmd, :trusted_proxies, ["10.0.0.0/8"])
      on_exit(fn -> restore_env(:trusted_proxies, previous) end)

      # ::ffff:10.0.0.5 (dual-stack socket peer)
      mapped_peer = {0, 0, 0, 0, 0, 0xFFFF, 0x0A00, 0x0005}

      conn =
        Plug.Test.conn(:get, "/login")
        |> with_peer(mapped_peer)
        |> Map.put(:remote_ip, mapped_peer)
        |> put_req_header("x-forwarded-proto", "http, https")
        |> put_req_header("x-forwarded-for", "198.51.100.77, 203.0.113.9, 10.0.0.2")
        |> TrustedProxy.call([])

      assert conn.scheme == :https
      assert conn.port == 443
      assert conn.remote_ip == {203, 0, 113, 9}
      assert conn.private[:refmd_trusted_proxy] == true
    end

    test "parse_env expands presets and bare IPs and rejects invalid entries" do
      assert "127.0.0.0/8" in TrustedProxy.parse_env("loopback")
      assert "10.0.0.0/8" in TrustedProxy.parse_env("private")

      assert TrustedProxy.parse_env("192.0.2.5, 2001:db8::1") == [
               "192.0.2.5/32",
               "2001:db8::1/128"
             ]

      assert_raise ArgumentError, fn ->
        TrustedProxy.parse_env("not-an-ip")
      end
    end
  end

  describe "Health endpoints" do
    test "GET /healthz bypasses HostGuard and works from Pod IP hosts" do
      previous = Application.get_env(:refmd, :allowed_hosts)
      Application.put_env(:refmd, :allowed_hosts, ["app.example.com"])
      on_exit(fn -> restore_env(:allowed_hosts, previous) end)

      conn =
        build_conn()
        |> Map.put(:host, "10.42.0.5")
        |> get("/healthz")

      assert conn.status == 200
      assert conn.resp_body == "ok\n"
      assert get_resp_header(conn, "cross-origin-embedder-policy") == []
      assert get_resp_header(conn, "cache-control") == ["no-store"]
    end

    test "GET /readyz answers private/loopback peers and refuses public peers" do
      private_conn =
        Plug.Test.conn(:get, "/readyz")
        |> with_peer({127, 0, 0, 1})
        |> Health.call([])

      assert private_conn.status == 200
      assert private_conn.resp_body == "ok\n"

      public_conn =
        Plug.Test.conn(:get, "/readyz")
        |> with_peer({203, 0, 113, 5})
        |> Health.call([])

      assert public_conn.status == 404
    end
  end

  describe "HostGuard" do
    test "rejects duplicate Host headers, trailing dots, and unknown hosts" do
      previous = Application.get_env(:refmd, :allowed_hosts)
      Application.put_env(:refmd, :allowed_hosts, ["app.example.com"])
      on_exit(fn -> restore_env(:allowed_hosts, previous) end)

      dup =
        Plug.Test.conn(:get, "/login")
        |> Map.put(:host, "app.example.com")
        |> Map.put(:req_headers, [{"host", "app.example.com"}, {"host", "evil.example"}])
        |> HostGuard.call([])

      assert dup.status == 400
      assert dup.halted

      trailing =
        Plug.Test.conn(:get, "/login")
        |> Map.put(:host, "app.example.com.")
        |> HostGuard.call([])

      assert trailing.status == 400
      assert trailing.halted

      unknown =
        build_conn()
        |> Map.put(:host, "evil.example")
        |> get("/login")

      assert unknown.status == 421
    end

    test "enforces bidirectional publication host isolation" do
      prev_pub = Application.get_env(:refmd, :publication_url)
      prev_hosts = Application.get_env(:refmd, :allowed_hosts)
      Application.put_env(:refmd, :publication_url, "https://pages.example.com")
      Application.put_env(:refmd, :allowed_hosts, ["www.example.com", "pages.example.com"])

      on_exit(fn ->
        restore_env(:publication_url, prev_pub)
        restore_env(:allowed_hosts, prev_hosts)
      end)

      # Publication host cannot access app, login, API, or service worker.
      for path <- ["/", "/login", "/api/server", "/sw.js"] do
        resp = build_conn() |> Map.put(:host, "pages.example.com") |> get(path)
        assert resp.status == 404, "expected 404 on publication host for #{path}"
      end

      # Publication host still serves /robots.txt and /p/*.
      assert build_conn()
             |> Map.put(:host, "pages.example.com")
             |> get("/robots.txt")
             |> Map.fetch!(:status) == 200

      # App host refuses /p/*.
      assert build_conn()
             |> Map.put(:host, "www.example.com")
             |> get("/p/anything")
             |> Map.fetch!(:status) == 404
    end
  end

  describe "ApiCsrf and binary attachment pipeline" do
    test "blocks cross-site, same-site, mismatched Origin, and form Content-Type on Cookie-authenticated API writes" do
      user = user_fixture()

      cross_site =
        build_conn()
        |> sign_in_conn(user)
        |> put_req_header("sec-fetch-site", "cross-site")
        |> post("/api/socket-token")

      assert json_response(cross_site, 403) == %{"error" => "cross_origin_forbidden"}

      same_site =
        build_conn()
        |> sign_in_conn(user)
        |> put_req_header("sec-fetch-site", "same-site")
        |> post("/api/socket-token")

      assert json_response(same_site, 403) == %{"error" => "cross_origin_forbidden"}

      bad_origin =
        build_conn()
        |> sign_in_conn(user)
        |> put_req_header("origin", "https://pages.example.com")
        |> post("/api/socket-token")

      assert json_response(bad_origin, 403) == %{"error" => "cross_origin_forbidden"}

      form_ct =
        build_conn()
        |> sign_in_conn(user)
        |> put_req_header("sec-fetch-site", "same-origin")
        |> put_req_header("content-type", "application/x-www-form-urlencoded")
        |> post("/api/socket-token")

      assert json_response(form_ct, 415) == %{"error" => "unsupported_media_type"}

      # Same-origin bodyless POST continues to succeed.
      ok =
        build_conn()
        |> sign_in_conn(user)
        |> put_req_header("sec-fetch-site", "same-origin")
        |> post("/api/socket-token")

      assert %{"token" => _} = json_response(ok, 200)
    end

    test "allows application/octet-stream on binary attachment upload route" do
      user = bound_user_fixture(:crypto.strong_rand_bytes(16))
      ws = Base.url_encode64(:crypto.strong_rand_bytes(16), padding: false)
      att = Base.url_encode64(:crypto.strong_rand_bytes(16), padding: false)

      conn =
        build_conn()
        |> sign_in_conn(user)
        |> put_req_header("sec-fetch-site", "same-origin")
        |> put_req_header("content-type", "application/octet-stream")
        |> put("/api/workspaces/#{ws}/attachments/#{att}/chunks/0", <<1, 2, 3>>)

      # Passes ApiCsrf (403 here is workspace non-membership from AttachmentController, not CSRF/415).
      assert json_response(conn, 403) == %{"error" => "forbidden"}
    end

    test "ApiCsrf.same_origin? compares scheme, host, and normalized port" do
      conn = %Plug.Conn{scheme: :https, host: "app.refmd.io", port: 443}
      assert ApiCsrf.same_origin?("https://app.refmd.io", conn)
      assert ApiCsrf.same_origin?("https://APP.REFMD.IO:443", conn)
      refute ApiCsrf.same_origin?("http://app.refmd.io", conn)
      refute ApiCsrf.same_origin?("https://pages.refmd.io", conn)
    end
  end

  describe "Isolation, DeepLinkGuard, and unused OAuth routes" do
    test "omits COEP/CORP on /.well-known/* endpoints" do
      conn = build_conn() |> get("/.well-known/oauth-authorization-server")
      assert conn.status == 200
      assert get_resp_header(conn, "cross-origin-embedder-policy") == []
      assert get_resp_header(conn, "cross-origin-resource-policy") == []
    end

    test "returns 404 JSON rather than 406 on unknown 1- and 2-segment paths with Accept: application/json" do
      for path <- ["/unknown-route", "/unknown/nested"] do
        conn =
          build_conn()
          |> put_req_header("accept", "application/json")
          |> get(path)

        assert conn.status == 404
        assert Jason.decode!(conn.resp_body) == %{"errors" => %{"detail" => "Not Found"}}
      end
    end

    test "does not mount unused OIDC configuration, userinfo, or introspection routes" do
      assert build_conn() |> get("/.well-known/openid-configuration") |> Map.fetch!(:status) ==
               404

      assert build_conn() |> options("/.well-known/openid-configuration") |> Map.fetch!(:status) ==
               404

      assert build_conn() |> get("/oauth/userinfo") |> Map.fetch!(:status) == 404
      assert build_conn() |> post("/oauth/introspect", %{}) |> Map.fetch!(:status) == 404
    end
  end

  describe "Enumeration resistance and GitRelay origin checks" do
    test "POST /register for an already confirmed email redirects identically to fresh registration" do
      existing = user_fixture("existing-enum@example.com")

      conn =
        build_conn()
        |> post("/register", %{
          "email" => to_string(existing.email),
          "password" => "a-brand-new-long-password",
          "password_confirmation" => "a-brand-new-long-password"
        })

      assert redirected_to(conn) ==
               "/login/code?" <> URI.encode_query(%{email: to_string(existing.email)})

      refute_email_sent()
    end

    test "EmailChange.request enforces rate limit before probing existing emails" do
      caller = user_fixture("caller-enum@example.com")
      taken = user_fixture("taken-enum@example.com")

      results =
        for _ <- 1..6 do
          EmailChange.request(caller, to_string(taken.email))
        end

      assert Enum.take(results, 5) == List.duplicate({:error, :email_taken}, 5)
      assert List.last(results) == {:error, :rate_limited}
    end

    test "GET /api/git-relay/connect rejects cross-origin browser upgrades" do
      cross_origin =
        build_conn()
        |> put_req_header("origin", "https://evil.example")
        |> get("/api/git-relay/connect?token=dummy")

      assert json_response(cross_origin, 403) == %{"error" => "cross_origin_forbidden"}

      cross_site =
        build_conn()
        |> put_req_header("sec-fetch-site", "cross-site")
        |> get("/api/git-relay/connect?token=dummy")

      assert json_response(cross_site, 403) == %{"error" => "cross_origin_forbidden"}
    end
  end

  defp restore_env(key, nil), do: Application.delete_env(:refmd, key)
  defp restore_env(key, val), do: Application.put_env(:refmd, key, val)
end
