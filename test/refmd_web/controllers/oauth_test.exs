defmodule RefmdWeb.OAuthTest do
  use RefmdWeb.ConnCase, async: false

  import Ecto.Query
  import Refmd.AccountsFixtures

  @redirect "http://127.0.0.1:53111/oauth/callback"

  defp pkce do
    verifier = Base.url_encode64(:crypto.strong_rand_bytes(32), padding: false)
    challenge = Base.url_encode64(:crypto.hash(:sha256, verifier), padding: false)
    {verifier, challenge}
  end

  defp authorize_path(challenge, client \\ "refmd-desktop") do
    "/oauth/authorize?" <>
      URI.encode_query(%{
        response_type: "code",
        client_id: client,
        redirect_uri: @redirect,
        scope: "refmd offline_access",
        state: "state-1",
        code_challenge: challenge,
        code_challenge_method: "S256"
      })
  end

  test "a native client obtains an access token through the browser login" do
    {verifier, challenge} = pkce()
    path = authorize_path(challenge)

    # Without a session, the browser is sent to the login page.
    conn = get(build_conn(), path)
    login = redirected_to(conn)
    assert login =~ "/login?"
    assert URI.decode_query(URI.parse(login).query)["return_to"] == path

    user = bound_user_fixture(:crypto.strong_rand_bytes(16))

    # CSRF protection is enforced, as in a browser.
    enforce = &Plug.Conn.put_private(&1, :plug_skip_csrf_protection, false)

    conn =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{})
      |> RefmdWeb.Session.sign_in(user)
      |> enforce.()
      |> get(path)

    # The signed-in user approves the request on a consent page. The
    # decision's redirects end at the client's loopback address, which the
    # page's form-action allows, since browsers check every redirect that
    # follows a form's submission.
    page = html_response(conn, 200)
    assert page =~ "Allow RefMD for desktop to use your account?"
    assert page =~ to_string(user.email)
    assert page =~ "Sign in with another account"
    [policy] = get_resp_header(conn, "content-security-policy")
    assert policy =~ "form-action 'self' http://127.0.0.1:53111;"
    [digest] = Regex.run(~r/name="digest" value="([^"]+)"/, page, capture: :all_but_first)
    [csrf] = Regex.run(~r/name="_csrf_token"[^>]* value="([^"]+)"/, page, capture: :all_but_first)
    form = %{"digest" => digest, "decision" => "approve", "return_to" => path}

    assert_raise Plug.CSRFProtection.InvalidCSRFTokenError, fn ->
      conn |> recycle() |> enforce.() |> post("/oauth/consent", form)
    end

    conn =
      conn
      |> recycle()
      |> enforce.()
      |> post("/oauth/consent", Map.put(form, "_csrf_token", csrf))

    assert redirected_to(conn) == path

    # A request with other parameters needs its own approval.
    {_other_verifier, other_challenge} = pkce()

    assert conn |> recycle() |> get(authorize_path(other_challenge)) |> html_response(200) =~
             "Allow"

    conn = conn |> recycle() |> get(path)
    callback = URI.parse(redirected_to(conn))
    assert "#{callback.scheme}://#{callback.host}:#{callback.port}#{callback.path}" == @redirect
    params = URI.decode_query(callback.query)
    assert params["state"] == "state-1"

    token =
      build_conn()
      |> put_req_header("content-type", "application/x-www-form-urlencoded")
      |> post(
        "/oauth/token",
        URI.encode_query(%{
          grant_type: "authorization_code",
          code: params["code"],
          redirect_uri: @redirect,
          client_id: "refmd-desktop",
          code_verifier: verifier
        })
      )
      |> json_response(200)

    assert token["token_type"] == "Bearer"
    assert is_binary(token["refresh_token"])

    body =
      build_conn()
      |> put_req_header("authorization", "Bearer " <> token["access_token"])
      |> post(~p"/api/socket-token")
      |> json_response(200)

    assert {:ok, user_id} = RefmdWeb.SocketToken.verify(body["token"])
    assert user_id == user.id

    # The granted OAuth client appears in the user's active session list and
    # can be revoked individually, invalidating subsequent refresh attempts.
    session_conn =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{})
      |> RefmdWeb.Session.sign_in(user)

    %{"sessions" => sessions} =
      session_conn
      |> get(~p"/api/account/sessions")
      |> json_response(200)

    oauth_session = Enum.find(sessions, &(&1["kind"] == "oauth"))
    assert oauth_session != nil
    assert oauth_session["label"] == "refmd-desktop"

    revoke_conn =
      session_conn
      |> recycle()
      |> Phoenix.ConnTest.init_test_session(%{})
      |> RefmdWeb.Session.sign_in(user)
      |> delete(~p"/api/account/sessions/oauth/#{oauth_session["id"]}")

    assert revoke_conn.status == 204

    refresh_conn =
      build_conn()
      |> put_req_header("content-type", "application/x-www-form-urlencoded")
      |> post(
        "/oauth/token",
        URI.encode_query(%{
          grant_type: "refresh_token",
          refresh_token: token["refresh_token"],
          client_id: "refmd-desktop"
        })
      )

    assert refresh_conn.status == 400

    # Account deletion removes remaining Attesto OAuth records (including revoked
    # refresh token rows / authorization codes) matched by the `usr_` subject.
    subject = Refmd.AuthZ.PrincipalStore.subject(user.id)

    assert Refmd.Repo.aggregate(
             from(r in "attesto_refresh_tokens", where: r.subject == ^subject),
             :count
           ) +
             Refmd.Repo.aggregate(
               from(a in "attesto_authorization_codes", where: a.subject == ^subject),
               :count
             ) >= 1

    assert :ok = Refmd.Accounts.Sessions.delete_all_for_user(user.id)

    assert Refmd.Repo.aggregate(
             from(r in "attesto_refresh_tokens", where: r.subject == ^subject),
             :count
           ) == 0

    assert Refmd.Repo.aggregate(
             from(a in "attesto_authorization_codes", where: a.subject == ^subject),
             :count
           ) == 0
  end

  test "rejects unknown clients and redirects elsewhere than the loopback" do
    {_verifier, challenge} = pkce()
    conn = get(build_conn(), authorize_path(challenge, "unknown"))
    assert conn.status in [400, 401]

    bad =
      String.replace(
        authorize_path(challenge),
        URI.encode_www_form(@redirect),
        URI.encode_www_form("https://attacker.example/cb")
      )

    conn = get(build_conn(), bad)
    assert conn.status == 400
  end

  test "switching account from OAuth consent drops the session and preserves local return_to" do
    {_verifier, challenge} = pkce()
    path = authorize_path(challenge)
    user = bound_user_fixture(:crypto.strong_rand_bytes(16))

    conn =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{})
      |> RefmdWeb.Session.sign_in(user)
      |> post("/logout", %{"return_to" => path})

    assert redirected_to(conn) == "/login?" <> URI.encode_query(%{return_to: path})

    # External return_to is ignored on logout.
    conn =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{})
      |> RefmdWeb.Session.sign_in(user)
      |> post("/logout", %{"return_to" => "https://attacker.example/phish"})

    assert redirected_to(conn) == "/login"
  end
end
