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

    test "ignores attacker-injected garbage tokens to the left of the real client IP" do
      previous = Application.get_env(:refmd, :trusted_proxies)
      Application.put_env(:refmd, :trusted_proxies, ["10.0.0.0/8"])
      on_exit(fn -> restore_env(:trusted_proxies, previous) end)

      conn =
        Plug.Test.conn(:get, "/login")
        |> with_peer({10, 0, 0, 5})
        |> Map.put(:remote_ip, {10, 0, 0, 5})
        |> put_req_header("x-forwarded-for", "not-an-ip, 203.0.113.42, 10.0.0.2")
        |> TrustedProxy.call([])

      assert conn.remote_ip == {203, 0, 113, 42}
      refute conn.private[:refmd_forwarded_for_invalid]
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

    test "GET /readyz answers private/loopback peers and refuses public peers (direct or proxied)" do
      previous = Application.get_env(:refmd, :trusted_proxies)
      Application.put_env(:refmd, :trusted_proxies, ["127.0.0.0/8"])
      on_exit(fn -> restore_env(:trusted_proxies, previous) end)

      private_conn =
        Plug.Test.conn(:get, "/readyz")
        |> with_peer({127, 0, 0, 1})
        |> Map.put(:remote_ip, {127, 0, 0, 1})
        |> TrustedProxy.call([])
        |> Health.call([])

      assert private_conn.status == 200
      assert private_conn.resp_body == "ok\n"

      public_direct =
        Plug.Test.conn(:get, "/readyz")
        |> with_peer({203, 0, 113, 5})
        |> Map.put(:remote_ip, {203, 0, 113, 5})
        |> TrustedProxy.call([])
        |> Health.call([])

      assert public_direct.status == 404

      # Public client arriving through a trusted local reverse proxy must be rejected.
      public_proxied =
        Plug.Test.conn(:get, "/readyz")
        |> with_peer({127, 0, 0, 1})
        |> Map.put(:remote_ip, {127, 0, 0, 1})
        |> put_req_header("x-forwarded-for", "203.0.113.5")
        |> TrustedProxy.call([])
        |> Health.call([])

      assert public_proxied.status == 404

      # Malformed rightmost XFF from a proxy fails closed as well.
      malformed_proxied =
        Plug.Test.conn(:head, "/readyz")
        |> with_peer({127, 0, 0, 1})
        |> Map.put(:remote_ip, {127, 0, 0, 1})
        |> put_req_header("x-forwarded-for", "garbage")
        |> TrustedProxy.call([])
        |> Health.call([])

      assert malformed_proxied.status == 404
      assert malformed_proxied.resp_body == ""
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

      # Publication host cannot access app, login, API, service worker, or WebSocket endpoints.
      for path <- [
            "/",
            "/login",
            "/api/server",
            "/sw.js",
            "/socket/websocket",
            "/guest_socket/websocket"
          ] do
        resp = build_conn() |> Map.put(:host, "pages.example.com") |> get(path)
        assert resp.status == 404, "expected 404 on publication host for #{path}"
      end

      # Unknown host is also rejected before `:socket_dispatch`.
      unknown_ws = build_conn() |> Map.put(:host, "evil.example") |> get("/socket/websocket")
      assert unknown_ws.status == 421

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
        assert JSON.decode!(conn.resp_body) == %{"errors" => %{"detail" => "Not Found"}}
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

    test "EmailChange.confirm checks verification code before email_in_use?" do
      caller = user_fixture("caller-confirm-enum@example.com")
      taken = user_fixture("taken-confirm-enum@example.com")

      assert {:error, :invalid_code} =
               EmailChange.confirm(caller, to_string(taken.email), "00000000")
    end

    test "API-triggered emails preserve locale from Accept-Language without setting cookies" do
      caller = user_fixture("caller-locale-api@example.com")
      new_email = "localized-#{System.unique_integer([:positive])}@example.com"

      conn =
        build_conn()
        |> sign_in_conn(caller)
        |> put_req_header("accept-language", "ja")
        |> post("/api/account/email/request", %{"email" => new_email})

      assert conn.status == 204
      assert conn.assigns.locale == "ja"
      refute Map.has_key?(conn.resp_cookies, "refmd_locale")
      assert_email_sent(to: [{"", new_email}])
    end

    test "Locale plug resolves supported languages and emits BCP 47 HTML lang attributes" do
      for {header, expected_locale, expected_lang} <- [
            {"de-DE,de;q=0.9", "de", "de"},
            {"fr-FR,fr;q=0.9", "fr", "fr"},
            {"ko-KR,ko;q=0.9", "ko", "ko"},
            {"zh-CN,zh;q=0.9", "zh_CN", "zh-CN"},
            {"zh-Hans-SG", "zh_CN", "zh-CN"},
            {"zh-SG", "zh_CN", "zh-CN"},
            {"zh-TW", "en", "en"},
            {"zh-Hant-HK", "en", "en"}
          ] do
        conn =
          build_conn()
          |> put_req_header("accept-language", header)
          |> get("/login")

        assert conn.assigns.locale == expected_locale
        assert conn.resp_body =~ ~r/<html[^>]*\blang="#{Regex.escape(expected_lang)}"/
      end

      assert RefmdWeb.Plugs.Locale.html_lang("zh_CN") == "zh-CN"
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
