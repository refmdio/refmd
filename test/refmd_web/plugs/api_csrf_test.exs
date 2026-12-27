defmodule RefmdWeb.Plugs.ApiCsrfTest do
  use RefmdWeb.ConnCase, async: true

  alias Refmd.AccountsFixtures
  alias RefmdWeb.Plugs.ApiCsrf

  test "rejects cross-site Sec-Fetch-Site, cross-origin Origin, and form content-type", %{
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

  test "validates Referer, multiple Origin headers, and default http/https ports" do
    user = AccountsFixtures.user_fixture()

    assert build_conn()
           |> Phoenix.ConnTest.init_test_session(%{})
           |> RefmdWeb.Session.sign_in(user)
           |> put_req_header("referer", "https://evil.example/page")
           |> post("/api/socket-token")
           |> json_response(403)

    assert build_conn()
           |> Phoenix.ConnTest.init_test_session(%{})
           |> RefmdWeb.Session.sign_in(user)
           |> put_req_header("referer", "http://www.example.com/app")
           |> post("/api/socket-token")
           |> json_response(200)

    assert build_conn()
           |> Phoenix.ConnTest.init_test_session(%{})
           |> RefmdWeb.Session.sign_in(user)
           |> Map.update!(:req_headers, fn h ->
             [{"origin", "http://www.example.com"}, {"origin", "http://www.example.com"} | h]
           end)
           |> post("/api/socket-token")
           |> json_response(403)

    https_conn =
      Plug.Test.conn(:post, "/api/socket-token") |> Map.merge(%{scheme: :https, port: 443})

    http_conn =
      Plug.Test.conn(:post, "/api/socket-token") |> Map.merge(%{scheme: :http, port: 80})

    assert ApiCsrf.same_origin?("https://www.example.com", https_conn)
    assert ApiCsrf.same_origin?("http://www.example.com", http_conn)
    refute ApiCsrf.same_origin?(nil, http_conn)
  end
end
