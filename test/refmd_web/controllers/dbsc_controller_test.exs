defmodule RefmdWeb.DbscControllerTest do
  use RefmdWeb.ConnCase, async: false

  import Refmd.AccountsFixtures

  alias Refmd.Accounts.{DbscSession, SignOut}
  alias Refmd.Repo
  alias RefmdWeb.DbscController

  defp sign_dbsc_jwt(jwk, alg, challenge, opts \\ []) do
    include_jwk? = Keyword.get(opts, :include_jwk, false)
    typ = Keyword.get(opts, :typ, "dbsc+jwt")

    header =
      %{"alg" => alg, "typ" => typ}
      |> then(fn h ->
        if include_jwk? do
          {_, pub} = jwk |> JOSE.JWK.to_public() |> JOSE.JWK.to_map()
          Map.put(h, "jwk", pub)
        else
          h
        end
      end)

    payload = JSON.encode!(%{"jti" => challenge, "iat" => System.system_time(:second)})
    {_, jwt} = JOSE.JWS.sign(jwk, payload, header) |> JOSE.JWS.compact()
    jwt
  end

  defp extract_registration_challenge(conn) do
    [header] = get_resp_header(conn, "secure-session-registration")
    assert header =~ ~s|(ES384 ES256 RS256); path="/api/dbsc/register"; challenge="|
    [challenge] = Regex.run(~r/challenge="([^"]+)"/, header, capture: :all_but_first)
    challenge
  end

  defp extract_refresh_challenge(conn) do
    [header] = get_resp_header(conn, "secure-session-challenge")
    [challenge, sid] = Regex.run(~r/^"([^"]+)"; id="([^"]+)"$/, header, capture: :all_but_first)
    {challenge, sid}
  end

  defp sign_in_conn(user) do
    build_conn()
    |> Phoenix.ConnTest.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
  end

  test "non-DBSC browsers keep working without calling /api/dbsc/register" do
    user = bound_user_fixture(:crypto.strong_rand_bytes(16))
    conn = sign_in_conn(user)
    _challenge = extract_registration_challenge(conn)

    resp =
      conn
      |> post(~p"/api/socket-token")
      |> json_response(200)

    assert is_binary(resp["token"])
  end

  test "full DBSC lifecycle: register, enforce short-lived cookie, refresh, prevent replay, and terminate" do
    user = bound_user_fixture(:crypto.strong_rand_bytes(16))
    key = JOSE.JWK.generate_key({:ec, "P-384"})
    wrong_key = JOSE.JWK.generate_key({:ec, "P-384"})

    signed_in = sign_in_conn(user)
    reg_challenge = extract_registration_challenge(signed_in)
    user_token = Plug.Conn.get_session(signed_in, "user_token")

    # Cross-site registration attempts are rejected.
    cross_site =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{"user_token" => user_token})
      |> put_req_header("sec-fetch-site", "cross-site")
      |> put_req_header(
        "secure-session-response",
        sign_dbsc_jwt(key, "ES384", reg_challenge, include_jwk: true)
      )
      |> post("/api/dbsc/register")

    assert cross_site.status == 403

    # Embedding private JWK fields is rejected.
    {_, priv_map} = JOSE.JWK.to_map(key)
    priv_header = %{"alg" => "ES384", "typ" => "dbsc+jwt", "jwk" => priv_map}

    {_, bad_jwt} =
      JOSE.JWS.sign(key, JSON.encode!(%{"jti" => reg_challenge}), priv_header)
      |> JOSE.JWS.compact()

    bad_reg =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{"user_token" => user_token})
      |> put_req_header("sec-fetch-site", "same-origin")
      |> put_req_header("secure-session-response", bad_jwt)
      |> post("/api/dbsc/register")

    assert bad_reg.status == 401

    # Valid registration binds the session and sets the short-lived DBSC cookie.
    reg_conn =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{"user_token" => user_token})
      |> put_req_header("sec-fetch-site", "same-origin")
      |> put_req_header(
        "secure-session-response",
        sign_dbsc_jwt(key, "ES384", reg_challenge, include_jwk: true)
      )
      |> post("/api/dbsc/register")

    instructions = json_response(reg_conn, 200)
    session_id = instructions["session_identifier"]
    assert is_binary(session_id)
    assert instructions["refresh_url"] == "/api/dbsc/refresh"
    assert instructions["scope"]["include_site"] == false
    assert instructions["scope"]["defer_requests"] == true
    assert [%{"type" => "cookie", "name" => cookie_name}] = instructions["credentials"]
    assert cookie_name == DbscController.cookie_name()

    dbsc_cookie = reg_conn.resp_cookies[DbscController.cookie_name()].value
    assert is_binary(dbsc_cookie)

    # Re-registering the same session is rejected.
    dup_reg =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{"user_token" => user_token})
      |> put_req_header("sec-fetch-site", "same-origin")
      |> put_req_header(
        "secure-session-response",
        sign_dbsc_jwt(key, "ES384", reg_challenge, include_jwk: true)
      )
      |> post("/api/dbsc/register")

    assert dup_reg.status == 409

    # A stolen session cookie WITHOUT the short-lived DBSC cookie is rejected.
    stolen_conn =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{"user_token" => user_token})
      |> post(~p"/api/socket-token")

    assert stolen_conn.status == 401

    # A tampered DBSC cookie is also rejected.
    forged_conn =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{"user_token" => user_token})
      |> put_req_cookie(DbscController.cookie_name(), "forged-cookie-value")
      |> post(~p"/api/socket-token")

    assert forged_conn.status == 401

    # Presenting both the session cookie and valid DBSC cookie succeeds.
    ok_conn =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{"user_token" => user_token})
      |> put_req_cookie(DbscController.cookie_name(), dbsc_cookie)
      |> post(~p"/api/socket-token")

    assert json_response(ok_conn, 200)["token"] |> is_binary()

    # Step 1 of refresh: without proof, server returns 403 + Secure-Session-Challenge.
    challenge_conn =
      build_conn()
      |> put_req_header("sec-fetch-site", "same-origin")
      |> put_req_header("sec-secure-session-id", ~s|"#{session_id}"|)
      |> post("/api/dbsc/refresh")

    assert challenge_conn.status == 403
    {refresh_challenge, echoed_sid} = extract_refresh_challenge(challenge_conn)
    assert echoed_sid == session_id

    # Proof signed by the wrong key is rejected with a fresh challenge.
    wrong_proof_conn =
      build_conn()
      |> put_req_header("sec-fetch-site", "same-origin")
      |> put_req_header("sec-secure-session-id", ~s|"#{session_id}"|)
      |> put_req_header(
        "secure-session-response",
        sign_dbsc_jwt(wrong_key, "ES384", refresh_challenge)
      )
      |> post("/api/dbsc/refresh")

    assert wrong_proof_conn.status == 403
    refute Map.has_key?(wrong_proof_conn.resp_cookies, DbscController.cookie_name())
    {fresh_challenge, ^session_id} = extract_refresh_challenge(wrong_proof_conn)
    assert fresh_challenge != refresh_challenge

    # Proof signed by the bound key refreshes the short-lived cookie.
    valid_proof = sign_dbsc_jwt(key, "ES384", fresh_challenge)

    refresh_conn =
      build_conn()
      |> put_req_header("sec-fetch-site", "same-origin")
      |> put_req_header("sec-secure-session-id", ~s|"#{session_id}"|)
      |> put_req_header("secure-session-response", valid_proof)
      |> post("/api/dbsc/refresh")

    refresh_body = json_response(refresh_conn, 200)
    assert refresh_body["session_identifier"] == session_id
    new_cookie = refresh_conn.resp_cookies[DbscController.cookie_name()].value
    assert is_binary(new_cookie)

    # Replaying the exact same proof is rejected (challenge was consumed).
    replay_conn =
      build_conn()
      |> put_req_header("sec-fetch-site", "same-origin")
      |> put_req_header("sec-secure-session-id", ~s|"#{session_id}"|)
      |> put_req_header("secure-session-response", valid_proof)
      |> post("/api/dbsc/refresh")

    assert replay_conn.status == 403

    # The refreshed DBSC session works on API requests and reports last_used_at in sessions list.
    sessions_resp =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{"user_token" => user_token})
      |> put_req_cookie(DbscController.cookie_name(), new_cookie)
      |> get(~p"/api/account/sessions")
      |> json_response(200)

    dbsc_item = Enum.find(sessions_resp["sessions"], &(&1["label"] == "dbsc"))
    assert dbsc_item != nil
    assert dbsc_item["last_used_at"] != nil

    # Signing out everywhere revokes the DBSC session; refresh responds with continue: false.
    {:ok, _user} = SignOut.everywhere(user)

    terminated_conn =
      build_conn()
      |> put_req_header("sec-fetch-site", "same-origin")
      |> put_req_header("sec-secure-session-id", ~s|"#{session_id}"|)
      |> post("/api/dbsc/refresh")

    assert json_response(terminated_conn, 200) == %{
             "session_identifier" => session_id,
             "continue" => false
           }

    assert terminated_conn.resp_cookies[DbscController.cookie_name()].max_age == 0
    assert Repo.get_by!(DbscSession, session_id: session_id).revoked_at != nil
  end

  test "supports ES256 and RS256 browser TPM keys and terminates after browser logout" do
    for {alg, gen} <- [{"ES256", {:ec, "P-256"}}, {"RS256", {:rsa, 2048}}] do
      user = bound_user_fixture(:crypto.strong_rand_bytes(16))
      key = JOSE.JWK.generate_key(gen)
      signed_in = sign_in_conn(user)
      challenge = extract_registration_challenge(signed_in)
      user_token = Plug.Conn.get_session(signed_in, "user_token")

      reg_conn =
        build_conn()
        |> Phoenix.ConnTest.init_test_session(%{"user_token" => user_token})
        |> put_req_header("sec-fetch-site", "same-origin")
        |> put_req_header(
          "secure-session-response",
          sign_dbsc_jwt(key, alg, challenge, include_jwk: true)
        )
        |> post("/api/dbsc/register")

      %{"session_identifier" => session_id} = json_response(reg_conn, 200)

      logout_conn =
        build_conn()
        |> Phoenix.ConnTest.init_test_session(%{"user_token" => user_token})
        |> put_req_cookie(
          DbscController.cookie_name(),
          reg_conn.resp_cookies[DbscController.cookie_name()].value
        )
        |> post("/logout")

      assert redirected_to(logout_conn) == "/login"
      assert logout_conn.resp_cookies[DbscController.cookie_name()].max_age == 0

      after_logout =
        build_conn()
        |> put_req_header("sec-fetch-site", "same-origin")
        |> put_req_header("sec-secure-session-id", ~s|"#{session_id}"|)
        |> post("/api/dbsc/refresh")

      assert json_response(after_logout, 200) == %{
               "session_identifier" => session_id,
               "continue" => false
             }
    end
  end
end
