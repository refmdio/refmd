defmodule RefmdWeb.Plugs.SecurityAndCsrfTest do
  use RefmdWeb.ConnCase, async: false

  alias Refmd.AccountsFixtures

  setup do
    prev_git = Application.get_env(:refmd, :git_relay)
    on_exit(fn -> Application.put_env(:refmd, :git_relay, prev_git || []) end)
    :ok
  end

  test "ApiCsrf rejects cross-site Sec-Fetch-Site, cross-origin Origin, and form content-type", %{
    conn: conn
  } do
    user = AccountsFixtures.user_fixture()

    assert conn
           |> Phoenix.ConnTest.init_test_session(%{})
           |> RefmdWeb.Session.sign_in(user)
           |> put_req_header("sec-fetch-site", "cross-site")
           |> post("/api/socket-token")
           |> json_response(403)

    assert build_conn()
           |> Phoenix.ConnTest.init_test_session(%{})
           |> RefmdWeb.Session.sign_in(user)
           |> put_req_header("origin", "https://evil.example")
           |> post("/api/socket-token")
           |> json_response(403)

    assert build_conn()
           |> Phoenix.ConnTest.init_test_session(%{})
           |> RefmdWeb.Session.sign_in(user)
           |> put_req_header("sec-fetch-site", "same-origin")
           |> put_req_header("content-type", "application/x-www-form-urlencoded")
           |> post("/api/socket-token", "a=1")
           |> response(415)
  end

  test "AppSecurity CSP includes external git relay URL and handles HTTPS scheme" do
    Application.put_env(:refmd, :git_relay,
      enabled: true,
      url: "wss://relay.example:8443/ws"
    )

    csp_conn =
      Plug.Test.conn(:get, "/")
      |> Map.put(:scheme, :https)
      |> Map.put(:port, 443)
      |> RefmdWeb.Plugs.AppSecurity.call([])

    [csp] = get_resp_header(csp_conn, "content-security-policy")
    assert csp =~ "wss://relay.example:8443"
    assert csp =~ "wss://www.example.com"
  end

  test "ApiCsrf validates Referer, multiple Origin headers, Sec-Fetch-Site: none, and default ports" do
    alias RefmdWeb.Plugs.ApiCsrf

    user = AccountsFixtures.user_fixture()

    # Cross-origin Referer rejected with 403
    assert build_conn()
           |> Phoenix.ConnTest.init_test_session(%{})
           |> RefmdWeb.Session.sign_in(user)
           |> put_req_header("referer", "https://evil.example/page")
           |> post("/api/socket-token")
           |> json_response(403)

    # Same-origin Referer accepted
    assert build_conn()
           |> Phoenix.ConnTest.init_test_session(%{})
           |> RefmdWeb.Session.sign_in(user)
           |> put_req_header("referer", "http://www.example.com/app")
           |> post("/api/socket-token")
           |> json_response(200)

    # Multiple Origin headers rejected with 403
    assert build_conn()
           |> Phoenix.ConnTest.init_test_session(%{})
           |> RefmdWeb.Session.sign_in(user)
           |> Map.update!(:req_headers, fn h ->
             [{"origin", "http://www.example.com"}, {"origin", "http://www.example.com"} | h]
           end)
           |> post("/api/socket-token")
           |> json_response(403)

    # same_origin? with default https/http ports and non-binary input
    https_conn =
      Plug.Test.conn(:post, "/api/socket-token") |> Map.merge(%{scheme: :https, port: 443})

    http_conn =
      Plug.Test.conn(:post, "/api/socket-token") |> Map.merge(%{scheme: :http, port: 80})

    assert ApiCsrf.same_origin?("https://www.example.com", https_conn)
    assert ApiCsrf.same_origin?("http://www.example.com", http_conn)
    refute ApiCsrf.same_origin?(nil, http_conn)
  end

  test "TrustedProxy parses env, checks private/loopback CIDRs, rewrites http proto, and walks X-Forwarded-For" do
    alias RefmdWeb.Plugs.TrustedProxy

    assert TrustedProxy.init(:opts) == :opts
    assert is_list(TrustedProxy.loopback_cidrs())
    assert is_list(TrustedProxy.private_cidrs())
    assert TrustedProxy.parse_env(nil) == []
    refute TrustedProxy.private_ip?(:not_an_ip)

    prev = Application.get_env(:refmd, :trusted_proxies)
    on_exit(fn -> Application.put_env(:refmd, :trusted_proxies, prev || []) end)
    Application.put_env(:refmd, :trusted_proxies, TrustedProxy.loopback_cidrs())

    # HTTP proto rewrite + all-trusted X-Forwarded-For chain
    conn =
      Plug.Test.conn(:get, "/")
      |> Map.put(:remote_ip, {127, 0, 0, 1})
      |> put_req_header("x-forwarded-proto", "http")
      |> put_req_header("x-forwarded-for", "127.0.0.1, 127.0.0.1")
      |> TrustedProxy.call([])

    assert conn.scheme == :http
    assert conn.port == 80
    assert conn.remote_ip == {127, 0, 0, 1}

    # Malformed X-Forwarded-For falls back safely
    bad_conn =
      Plug.Test.conn(:get, "/")
      |> Map.put(:remote_ip, {127, 0, 0, 1})
      |> put_req_header("x-forwarded-for", "not-an-ip")
      |> TrustedProxy.call([])

    assert bad_conn.remote_ip == {127, 0, 0, 1}
  end

  test "HostGuard initializes, rejects empty host, and allows sitemap/favicon on publication host" do
    alias RefmdWeb.Plugs.HostGuard

    assert HostGuard.init(:opts) == :opts

    prev_pub = Application.get_env(:refmd, :publication_host)

    on_exit(fn ->
      if is_nil(prev_pub),
        do: Application.delete_env(:refmd, :publication_host),
        else: Application.put_env(:refmd, :publication_host, prev_pub)
    end)

    empty_host = Plug.Test.conn(:get, "/") |> Map.put(:host, "") |> HostGuard.call([])
    assert empty_host.status == 400 and empty_host.halted

    Application.put_env(:refmd, :publication_host, "pages.example.com")

    for path <- ["/sitemap.xml", "/favicon.ico"] do
      c =
        Plug.Test.conn(:get, path)
        |> Map.put(:host, "pages.example.com")
        |> HostGuard.call([])

      refute c.halted
    end
  end

  test "ConsentController returns 400 on missing or invalid consent decision params" do
    user = AccountsFixtures.user_fixture()

    conn =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{})
      |> RefmdWeb.Session.sign_in(user)

    assert conn |> post("/oauth/consent", %{}) |> response(400)

    assert build_conn()
           |> Phoenix.ConnTest.init_test_session(%{})
           |> RefmdWeb.Session.sign_in(user)
           |> post("/oauth/consent", %{"state" => "missing", "decision" => "approve"})
           |> response(400)
  end
end
