defmodule RefmdWeb.SessionControllerTest do
  use RefmdWeb.ConnCase, async: true

  import Refmd.AccountsFixtures

  alias Refmd.Accounts.Tokens
  alias RefmdWeb.DbscController

  defp signed_in_conn(user) do
    conn =
      build_conn()
      |> Plug.Test.init_test_session(%{})
      |> RefmdWeb.Session.sign_in(user)

    token = Plug.Conn.get_session(conn, "user_token")
    {conn, token}
  end

  test "POST /api/session/logout revokes session token, drops session and DBSC cookies, and returns 204 without form _csrf_token" do
    user = user_fixture()
    {conn, token} = signed_in_conn(user)
    assert {:ok, _, _} = Tokens.verify_session(token)

    resp =
      conn
      |> put_req_header("sec-fetch-site", "same-origin")
      |> put_req_header("content-type", "application/json")
      |> post("/api/session/logout", "{}")

    assert resp.status == 204
    assert resp.resp_body == ""
    assert get_resp_header(resp, "cache-control") == ["no-store"]
    assert Tokens.verify_session(token) == :error

    # Drops both the encrypted session cookie and the DBSC cookie.
    assert resp.private.plug_session_info == :drop
    assert %{max_age: 0} = resp.resp_cookies[DbscController.cookie_name()]
  end

  test "POST /api/session/logout returns 204 idempotently when already signed out or expired" do
    resp =
      build_conn()
      |> put_req_header("sec-fetch-site", "same-origin")
      |> put_req_header("content-type", "application/json")
      |> post("/api/session/logout", "{}")

    assert resp.status == 204
    assert resp.resp_body == ""
    assert get_resp_header(resp, "cache-control") == ["no-store"]
  end

  test "POST /api/session/logout rejects cross-origin requests and preserves active session" do
    user = user_fixture()
    {conn, token} = signed_in_conn(user)

    cross_site =
      conn
      |> put_req_header("sec-fetch-site", "cross-site")
      |> put_req_header("content-type", "application/json")
      |> post("/api/session/logout", "{}")

    assert json_response(cross_site, 403) == %{"error" => "cross_origin_forbidden"}

    same_site =
      conn
      |> put_req_header("sec-fetch-site", "same-site")
      |> put_req_header("content-type", "application/json")
      |> post("/api/session/logout", "{}")

    assert json_response(same_site, 403) == %{"error" => "cross_origin_forbidden"}

    bad_origin =
      conn
      |> put_req_header("origin", "https://evil.example")
      |> put_req_header("content-type", "application/json")
      |> post("/api/session/logout", "{}")

    assert json_response(bad_origin, 403) == %{"error" => "cross_origin_forbidden"}

    # Token remains active after rejected CSRF attempts.
    assert {:ok, _, _} = Tokens.verify_session(token)
  end

  test "POST /api/session/logout rejects form media types with 415 and preserves active session" do
    user = user_fixture()
    {conn, token} = signed_in_conn(user)

    for {media_type, body} <- [
          {"application/x-www-form-urlencoded", "a=1"},
          {"multipart/form-data; boundary=abc", "--abc--\r\n"},
          {"text/plain", "hello"}
        ] do
      resp =
        conn
        |> put_req_header("sec-fetch-site", "same-origin")
        |> put_req_header("content-type", media_type)
        |> post("/api/session/logout", body)

      assert json_response(resp, 415) == %{"error" => "unsupported_media_type"}
    end

    assert {:ok, _, _} = Tokens.verify_session(token)
  end

  test "POST /api/session/logout fails closed when Content-Type or all same-origin headers are missing" do
    user = user_fixture()
    {conn, token} = signed_in_conn(user)

    # Missing Content-Type even with Sec-Fetch-Site: same-origin -> 415
    missing_ct =
      conn
      |> put_req_header("sec-fetch-site", "same-origin")
      |> post("/api/session/logout")

    assert json_response(missing_ct, 415) == %{"error" => "unsupported_media_type"}

    # Missing all of Sec-Fetch-Site, Origin, and Referer even with application/json -> 403
    missing_origin =
      conn
      |> put_req_header("content-type", "application/json")
      |> post("/api/session/logout", "{}")

    assert json_response(missing_origin, 403) == %{"error" => "cross_origin_forbidden"}

    # Completely headerless/bodyless POST -> 403
    headerless = post(conn, "/api/session/logout")
    assert json_response(headerless, 403) == %{"error" => "cross_origin_forbidden"}

    # Active session remains untouched after all fail-closed rejections.
    assert {:ok, _, _} = Tokens.verify_session(token)

    # Same-origin Origin header (without Sec-Fetch-Site) + application/json succeeds -> 204.
    origin_ok =
      conn
      |> put_req_header("origin", "http://www.example.com")
      |> put_req_header("content-type", "application/json")
      |> post("/api/session/logout", "{}")

    assert origin_ok.status == 204
    assert Tokens.verify_session(token) == :error
  end
end
