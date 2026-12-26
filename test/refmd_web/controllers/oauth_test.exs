defmodule RefmdWeb.OAuthTest do
  use RefmdWeb.ConnCase, async: false

  import Ecto.Query
  import Refmd.AccountsFixtures

  @issuer "https://localhost:4000"
  @redirect "http://127.0.0.1:53111/oauth/callback"

  defp pkce do
    verifier = Base.url_encode64(:crypto.strong_rand_bytes(32), padding: false)
    challenge = Base.url_encode64(:crypto.hash(:sha256, verifier), padding: false)
    {verifier, challenge}
  end

  defp generate_dpop_key do
    if Attesto.MLDSA.supported?("ML-DSA-87") do
      {:ok, jwk} = Attesto.MLDSA.generate_key("ML-DSA-87")
      jwk
    else
      JOSE.JWK.generate_key({:ec, "P-384"})
    end
  end

  defp dpop_jkt(jwk) do
    public =
      case jwk do
        %{"kty" => "AKP"} -> Map.drop(jwk, ["priv"])
        %JOSE.JWK{} -> jwk |> JOSE.JWK.to_public() |> JOSE.JWK.to_map() |> elem(1)
      end

    {:ok, jkt} = Attesto.Thumbprint.of_jwk(public)
    jkt
  end

  defp build_dpop_proof(jwk, method, path, opts \\ []) do
    url = @issuer <> path

    proof_opts =
      opts
      |> Keyword.put(:post_quantum, true)

    {:ok, proof} = Attesto.DPoP.Proof.build(jwk, method, url, proof_opts)
    proof
  end

  defp push_par(dpop_key, challenge, opts \\ []) do
    client = Keyword.get(opts, :client, "refmd-desktop")
    redirect = Keyword.get(opts, :redirect, @redirect)

    form =
      URI.encode_query(%{
        response_type: "code",
        client_id: client,
        redirect_uri: redirect,
        scope: "refmd offline_access",
        state: "state-1",
        code_challenge: challenge,
        code_challenge_method: "S256",
        dpop_jkt: dpop_jkt(dpop_key)
      })

    first =
      build_conn()
      |> put_req_header("content-type", "application/x-www-form-urlencoded")
      |> put_req_header("dpop", build_dpop_proof(dpop_key, "POST", "/oauth/par"))
      |> post("/oauth/par", form)

    case first.status do
      201 ->
        {first, nil}

      400 ->
        case get_resp_header(first, "dpop-nonce") do
          [nonce] ->
            second =
              build_conn()
              |> put_req_header("content-type", "application/x-www-form-urlencoded")
              |> put_req_header(
                "dpop",
                build_dpop_proof(dpop_key, "POST", "/oauth/par", nonce: nonce)
              )
              |> post("/oauth/par", form)

            {second, nonce}

          _ ->
            {first, nil}
        end

      _ ->
        {first, nil}
    end
  end

  defp authorize_par_path(request_uri, client \\ "refmd-desktop") do
    "/oauth/authorize?" <>
      URI.encode_query(%{
        client_id: client,
        request_uri: request_uri
      })
  end

  defp direct_authorize_path(challenge, client \\ "refmd-desktop") do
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

  test "discovery advertises PAR, required DPoP, RFC 9207 iss, and no 256-bit DPoP curves" do
    metadata =
      build_conn()
      |> get("/.well-known/oauth-authorization-server")
      |> json_response(200)

    assert metadata["require_pushed_authorization_requests"] == true
    assert metadata["dpop_bound_access_tokens_required"] == true
    assert metadata["authorization_response_iss_parameter_supported"] == true
    assert metadata["pushed_authorization_request_endpoint"] == @issuer <> "/oauth/par"

    algs = metadata["dpop_signing_alg_values_supported"]
    assert algs == RefmdWeb.OAuth.dpop_allowed_algs()
    refute "ES256" in algs
    refute "Ed25519" in algs
    refute "EdDSA" in algs

    if Attesto.MLDSA.supported?("ML-DSA-87") do
      assert "ML-DSA-87" in algs
    else
      assert algs == ["ES384"]
    end
  end

  test "a native client obtains a DPoP-bound token through PAR and browser login" do
    {verifier, challenge} = pkce()
    dpop_key = generate_dpop_key()

    # Direct authorization without PAR is rejected with `error=invalid_request`.
    direct_conn = get(build_conn(), direct_authorize_path(challenge))
    assert direct_conn.status == 302

    assert URI.decode_query(URI.parse(redirected_to(direct_conn)).query)["error"] ==
             "invalid_request"

    # Push the authorization request via PAR with a DPoP proof.
    {par_conn, _nonce} = push_par(dpop_key, challenge)
    par = json_response(par_conn, 201)
    request_uri = par["request_uri"]
    assert String.starts_with?(request_uri, "urn:ietf:params:oauth:request_uri:")
    path = authorize_par_path(request_uri)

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
    {other_par_conn, _} = push_par(dpop_key, other_challenge)
    other_uri = json_response(other_par_conn, 201)["request_uri"]

    assert conn |> recycle() |> get(authorize_par_path(other_uri)) |> html_response(200) =~
             "Allow"

    conn = conn |> recycle() |> get(path)
    callback = URI.parse(redirected_to(conn))
    assert "#{callback.scheme}://#{callback.host}:#{callback.port}#{callback.path}" == @redirect
    params = URI.decode_query(callback.query)
    assert params["state"] == "state-1"
    assert params["iss"] == @issuer

    token_form =
      URI.encode_query(%{
        grant_type: "authorization_code",
        code: params["code"],
        redirect_uri: @redirect,
        client_id: "refmd-desktop",
        code_verifier: verifier
      })

    # Token exchange without DPoP proof is rejected.
    no_dpop =
      build_conn()
      |> put_req_header("content-type", "application/x-www-form-urlencoded")
      |> post("/oauth/token", token_form)

    assert no_dpop.status == 400

    # Token exchange with DPoP proof challenges for a nonce first, then succeeds.
    first_token =
      build_conn()
      |> put_req_header("content-type", "application/x-www-form-urlencoded")
      |> put_req_header("dpop", build_dpop_proof(dpop_key, "POST", "/oauth/token"))
      |> post("/oauth/token", token_form)

    assert first_token.status == 400
    assert json_response(first_token, 400)["error"] == "use_dpop_nonce"
    [token_nonce] = get_resp_header(first_token, "dpop-nonce")

    token =
      build_conn()
      |> put_req_header("content-type", "application/x-www-form-urlencoded")
      |> put_req_header(
        "dpop",
        build_dpop_proof(dpop_key, "POST", "/oauth/token", nonce: token_nonce)
      )
      |> post("/oauth/token", token_form)
      |> json_response(200)

    assert token["token_type"] == "DPoP"
    assert is_binary(token["refresh_token"])

    # Presenting the token as Bearer is rejected.
    bearer_attempt =
      build_conn()
      |> put_req_header("authorization", "Bearer " <> token["access_token"])
      |> post(~p"/api/socket-token")

    assert bearer_attempt.status == 401

    # Protected API requires a fresh DPoP-Nonce challenge + ath binding.
    first_api =
      build_conn()
      |> put_req_header("authorization", "DPoP " <> token["access_token"])
      |> put_req_header(
        "dpop",
        build_dpop_proof(dpop_key, "POST", "/api/socket-token",
          access_token: token["access_token"]
        )
      )
      |> post(~p"/api/socket-token")

    assert first_api.status == 401
    [api_nonce] = get_resp_header(first_api, "dpop-nonce")

    api_proof =
      build_dpop_proof(dpop_key, "POST", "/api/socket-token",
        access_token: token["access_token"],
        nonce: api_nonce
      )

    body =
      build_conn()
      |> put_req_header("authorization", "DPoP " <> token["access_token"])
      |> put_req_header("dpop", api_proof)
      |> post(~p"/api/socket-token")
      |> json_response(200)

    assert {:ok, user_id} = RefmdWeb.SocketToken.verify(body["token"])
    assert user_id == user.id

    # Replaying the exact same DPoP proof is rejected.
    replayed =
      build_conn()
      |> put_req_header("authorization", "DPoP " <> token["access_token"])
      |> put_req_header("dpop", api_proof)
      |> post(~p"/api/socket-token")

    assert replayed.status == 401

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
      |> put_req_header(
        "dpop",
        build_dpop_proof(dpop_key, "POST", "/oauth/token", nonce: token_nonce)
      )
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
    subject = Refmd.OAuth.PrincipalStore.subject(user.id)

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

  test "rejects 256-bit elliptic-curve DPoP proofs at PAR and token endpoints" do
    {_verifier, challenge} = pkce()
    es256_key = JOSE.JWK.generate_key({:ec, "P-256"})

    par_conn =
      build_conn()
      |> put_req_header("content-type", "application/x-www-form-urlencoded")
      |> put_req_header("dpop", build_dpop_proof(es256_key, "POST", "/oauth/par"))
      |> post(
        "/oauth/par",
        URI.encode_query(%{
          response_type: "code",
          client_id: "refmd-desktop",
          redirect_uri: @redirect,
          scope: "refmd offline_access",
          state: "state-es256",
          code_challenge: challenge,
          code_challenge_method: "S256"
        })
      )

    assert par_conn.status == 400
    assert json_response(par_conn, 400)["error"] == "invalid_dpop_proof"

    token_conn =
      build_conn()
      |> put_req_header("content-type", "application/x-www-form-urlencoded")
      |> put_req_header("dpop", build_dpop_proof(es256_key, "POST", "/oauth/token"))
      |> post(
        "/oauth/token",
        URI.encode_query(%{
          grant_type: "authorization_code",
          code: "dummy",
          redirect_uri: @redirect,
          client_id: "refmd-desktop",
          code_verifier: "dummy"
        })
      )

    assert token_conn.status == 400
    assert json_response(token_conn, 400)["error"] == "invalid_dpop_proof"
  end

  test "rejects unknown clients and redirects elsewhere than the loopback" do
    {_verifier, challenge} = pkce()
    dpop_key = generate_dpop_key()

    {unknown_conn, _} = push_par(dpop_key, challenge, client: "unknown")
    assert unknown_conn.status in [400, 401]

    {bad_redirect_conn, _} =
      push_par(dpop_key, challenge, redirect: "https://attacker.example/cb")

    assert bad_redirect_conn.status == 400
  end

  test "switching account from OAuth consent drops the session and preserves local return_to" do
    {_verifier, challenge} = pkce()
    dpop_key = generate_dpop_key()
    {par_conn, _} = push_par(dpop_key, challenge)
    request_uri = json_response(par_conn, 201)["request_uri"]
    path = authorize_par_path(request_uri)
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
