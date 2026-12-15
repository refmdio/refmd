defmodule RefmdWeb.PageControllerTest do
  use RefmdWeb.ConnCase

  test "GET /", %{conn: conn} do
    conn = get(conn, ~p"/")
    response = html_response(conn, 200)

    assert response =~ ~s(data-rust-ui="gpui")
  end

  test "share links open the web client", %{conn: conn} do
    page = conn |> get("/s/AAAAAAAAAAAAAAAAAAAAAA/AQEBAQEBAQEBAQEBAQEBAQ") |> html_response(200)
    assert page =~ ~s(data-rust-ui="gpui")
  end

  test "the web client's pages run only the server's scripts", %{conn: conn} do
    conn = get(conn, ~p"/")
    [policy] = get_resp_header(conn, "content-security-policy")
    assert policy =~ "script-src 'self' 'wasm-unsafe-eval';"
    assert policy =~ "connect-src 'self' https: "
    assert policy =~ "frame-ancestors 'none'"
    refute policy =~ "unsafe-inline';" and policy =~ "script-src 'self' 'unsafe-inline'"

    page = html_response(conn, 200)
    # Every script on the page has a source; none is inline.
    assert Regex.scan(~r/<script(?![^>]*\bsrc=)[^>]*>/, page) == []
    refute page =~ "<style"
  end

  test "the web client can be installed and start offline", %{conn: conn} do
    page = conn |> get(~p"/") |> html_response(200)
    assert page =~ ~s(rel="manifest" href="/manifest.webmanifest")
    # The client registers the service worker itself.
    refute page =~ "client.js"
    assert page =~ ~s(<meta name="csrf-token")

    manifest = build_conn() |> get("/manifest.webmanifest")
    assert manifest.status == 200
    assert %{"start_url" => "/", "display" => "standalone"} = Jason.decode!(manifest.resp_body)

    worker = build_conn() |> get("/sw.js")
    assert worker.status == 200
    assert [type] = get_resp_header(worker, "content-type")
    assert type =~ "javascript"
    # The worker never answers API requests or sockets from its cache.
    refute worker.resp_body =~ "/api"
  end

  test "the client's origin is cross-origin isolated, published pages are not", %{conn: conn} do
    page = get(conn, ~p"/")
    assert get_resp_header(page, "cross-origin-embedder-policy") == ["require-corp"]
    assert get_resp_header(page, "cross-origin-opener-policy") == ["same-origin"]

    worker = build_conn() |> get("/sw.js")
    assert get_resp_header(worker, "cross-origin-embedder-policy") == ["require-corp"]
    assert get_resp_header(worker, "cross-origin-resource-policy") == ["same-origin"]

    published = build_conn() |> get("/p/none")
    assert get_resp_header(published, "cross-origin-embedder-policy") == []

    login = build_conn() |> get("/login")
    assert get_resp_header(login, "cross-origin-embedder-policy") == []
  end

  test "REFMD_WEB_CLIENT=false disables web client routes while keeping login and API", %{
    conn: conn
  } do
    previous = Application.get_env(:refmd, :web_client_enabled, true)
    Application.put_env(:refmd, :web_client_enabled, false)

    on_exit(fn -> Application.put_env(:refmd, :web_client_enabled, previous) end)

    assert text_response(get(conn, ~p"/"), 404) =~ "disabled"

    assert text_response(
             get(build_conn(), "/s/AAAAAAAAAAAAAAAAAAAAAA/AQEBAQEBAQEBAQEBAQEBAQ"),
             404
           ) =~ "disabled"

    assert html_response(get(build_conn(), ~p"/login"), 200) =~ "Sign in"
    assert json_response(get(build_conn(), ~p"/api/server"), 200)["protocol"] != nil
  end
end
