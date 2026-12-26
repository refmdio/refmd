defmodule RefmdWeb.AuthControllerTest do
  use RefmdWeb.ConnCase, async: false

  alias Refmd.Accounts.ExternalAuth
  alias Refmd.AccountsFixtures

  defmodule FakeOidcPlug do
    @behaviour Plug

    import Plug.Conn

    def init(opts), do: opts

    def call(conn, opts) do
      agent = Keyword.fetch!(opts, :agent)
      state = Agent.get(agent, & &1)
      base_url = state.base_url

      case {conn.method, conn.request_path} do
        {"GET", "/.well-known/openid-configuration"} ->
          body =
            JSON.encode!(%{
              "issuer" => base_url,
              "authorization_endpoint" => base_url <> "/authorize",
              "token_endpoint" => base_url <> "/token",
              "userinfo_endpoint" => base_url <> "/userinfo",
              "jwks_uri" => base_url <> "/jwks",
              "response_types_supported" => ["code"],
              "id_token_signing_alg_values_supported" => ["RS256"]
            })

          conn |> put_resp_content_type("application/json") |> send_resp(200, body)

        {"GET", "/jwks"} ->
          conn
          |> put_resp_content_type("application/json")
          |> send_resp(200, JSON.encode!(%{"keys" => [state.jwk]}))

        {"POST", "/token"} ->
          {:ok, raw, conn} = read_body(conn)
          params = URI.decode_query(raw)
          now = System.system_time(:second)

          claims =
            %{
              "iss" => base_url,
              "aud" => state.client_id,
              "exp" => now + 3600,
              "iat" => now,
              "nonce" => state.nonce,
              "sub" => state.sub,
              "email" => state.email,
              "email_verified" => state.email_verified
            }
            |> Enum.reject(fn {_k, v} -> is_nil(v) end)
            |> Map.new()

          header =
            Base.url_encode64(
              JSON.encode!(%{"alg" => "RS256", "typ" => "JWT", "kid" => "k1"}),
              padding: false
            )

          payload = Base.url_encode64(JSON.encode!(claims), padding: false)
          signing_input = header <> "." <> payload

          sig =
            :public_key.sign(signing_input, :sha256, state.rsa_priv)
            |> Base.url_encode64(padding: false)

          id_token = signing_input <> "." <> sig

          resp =
            JSON.encode!(%{
              "access_token" => "access-" <> (params["code"] || "1"),
              "refresh_token" => "refresh-1",
              "token_type" => "Bearer",
              "expires_in" => 3600,
              "id_token" => id_token
            })

          conn |> put_resp_content_type("application/json") |> send_resp(200, resp)

        {"GET", "/userinfo"} ->
          body =
            %{
              "sub" => state.sub,
              "email" => state.email,
              "email_verified" => state.email_verified
            }
            |> Enum.reject(fn {_k, v} -> is_nil(v) end)
            |> Map.new()
            |> JSON.encode!()

          conn |> put_resp_content_type("application/json") |> send_resp(200, body)

        _ ->
          send_resp(conn, 404, "not found")
      end
    end
  end

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})

    prev =
      for key <- [Refmd.Accounts, :oidc, :oidc_providers, :github], into: %{} do
        {key, Application.get_env(:refmd, key)}
      end

    on_exit(fn ->
      for {key, val} <- prev do
        if is_nil(val),
          do: Application.delete_env(:refmd, key),
          else: Application.put_env(:refmd, key, val)
      end
    end)

    :ok
  end

  defp sign_in_browser(conn, user) do
    conn
    |> Phoenix.ConnTest.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
  end

  test "handles unconfigured providers, GitHub authorize_url, link flows, and callback error paths",
       %{conn: conn} do
    Application.put_env(:refmd, Refmd.Accounts, login_methods: [:password])
    Application.delete_env(:refmd, :oidc)
    Application.delete_env(:refmd, :oidc_providers)
    Application.delete_env(:refmd, :github)

    assert {:error, :not_configured} = ExternalAuth.authorize_url(:github)
    assert {:error, :not_configured} = ExternalAuth.authorize_url(:oidc)
    assert {:error, :not_configured} = ExternalAuth.authorize_url({:oidc, "corp"})
    assert {:error, :not_configured} = ExternalAuth.authorize_url(:unknown)
    assert {:error, :invalid_callback} = ExternalAuth.callback(:github, nil, nil)

    # Disabled providers return 404 on request, callback, and link
    assert conn |> get("/auth/user/github") |> response(404)
    assert build_conn() |> get("/auth/user/oidc") |> response(404)
    assert build_conn() |> get("/auth/user/unknown") |> response(404)
    assert build_conn() |> get("/auth/user/github/callback") |> response(404)
    assert build_conn() |> get("/account/link/github") |> response(404)

    # Enable GitHub provider -> authorize_url & controller redirect work without network
    Application.put_env(:refmd, Refmd.Accounts, login_methods: [:password, :github])

    Application.put_env(:refmd, :github,
      client_id: "gh-client-id",
      client_secret: "gh-secret",
      redirect_uri: "http://localhost:4000/auth/user/github/callback"
    )

    assert {:ok, %{url: url, session_params: session_params}} =
             ExternalAuth.authorize_url(:github)

    assert String.starts_with?(url, "https://github.com/login/oauth/authorize")
    assert is_map(session_params)

    req_conn = build_conn() |> get("/auth/user/github")
    assert req_conn.status == 302
    assert [loc] = get_resp_header(req_conn, "location")
    assert String.starts_with?(loc, "https://github.com/login/oauth/authorize")

    # /account/link/github unauthenticated redirects to /login; authenticated sets linking_user_id
    unauth_link = build_conn() |> get("/account/link/github")
    assert redirected_to(unauth_link) == "/login"

    user = AccountsFixtures.user_fixture()

    auth_link =
      build_conn()
      |> sign_in_browser(user)
      |> get("/account/link/github")

    assert redirected_to(auth_link) == "/auth/user/github"
    assert get_session(auth_link, :linking_user_id) == user.id

    # Callback with mismatched provider in session fails cleanly and redirects to /login
    mismatch =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{
        oauth_session_params: %{"provider" => "oidc", "params" => %{}}
      })
      |> get("/auth/user/github/callback", %{"code" => "abc", "state" => "xyz"})

    assert redirected_to(mismatch) == "/login"

    # Callback while linking fails cleanly and redirects to return_to
    linking_fail =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{
        linking_user_id: user.id,
        return_to: "/settings/account",
        oauth_session_params: %{"provider" => "oidc", "params" => %{}}
      })
      |> get("/auth/user/github/callback", %{"code" => "abc"})

    assert redirected_to(linking_fail) == "/settings/account"
  end

  test "completes OIDC sign-in, repeat identity lookup, linking, mismatch, unverified email, and missing sub",
       %{conn: conn} do
    secret = "test-oidc-client-secret-32-bytes-long!"
    rsa_priv = :public_key.generate_key({:rsa, 2048, 65537})
    {:RSAPrivateKey, _, modulus, pub_exp, _, _, _, _, _, _, _} = rsa_priv

    jwk = %{
      "kty" => "RSA",
      "kid" => "k1",
      "use" => "sig",
      "alg" => "RS256",
      "n" => Base.url_encode64(:binary.encode_unsigned(modulus), padding: false),
      "e" => Base.url_encode64(:binary.encode_unsigned(pub_exp), padding: false)
    }

    agent =
      start_supervised!(
        {Agent,
         fn ->
           %{
             base_url: "",
             client_id: "refmd-oidc-test",
             client_secret: secret,
             rsa_priv: rsa_priv,
             jwk: jwk,
             nonce: nil,
             sub: "oidc-user-42",
             email: "oidc-user@example.com",
             email_verified: true
           }
         end}
      )

    server_pid =
      start_supervised!(
        {Bandit,
         plug: {FakeOidcPlug, agent: agent}, ip: {127, 0, 0, 1}, port: 0, startup_log: false}
      )

    {:ok, {_ip, port}} = ThousandIsland.listener_info(server_pid)
    base_url = "http://127.0.0.1:#{port}"
    Agent.update(agent, &Map.put(&1, :base_url, base_url))

    Application.put_env(:refmd, Refmd.Accounts, login_methods: [:password, :oidc])

    oidc_cfg = [
      client_id: "refmd-oidc-test",
      client_secret: secret,
      base_url: base_url,
      redirect_uri: "http://localhost:4000/auth/user/oidc/callback"
    ]

    Application.put_env(:refmd, :oidc, oidc_cfg)

    Application.put_env(:refmd, :oidc_providers, %{
      "corp" => Map.new(oidc_cfg)
    })

    # 1. Request redirect via AuthController (default :oidc)
    req_conn = conn |> get("/auth/user/oidc")
    assert req_conn.status == 302
    stored = get_session(req_conn, :oauth_session_params)
    assert stored["provider"] == "oidc"
    session_params = stored["params"]
    Agent.update(agent, &Map.put(&1, :nonce, session_params[:nonce]))

    # 2. Callback creates new user & identity, confirms user, and signs in
    cb_conn =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{oauth_session_params: stored})
      |> get("/auth/user/oidc/callback", %{
        "code" => "code-1",
        "state" => session_params[:state]
      })

    assert cb_conn.status == 302
    assert redirected_to(cb_conn) == "/"
    assert {:ok, created_user} = Refmd.Accounts.get_user_by_email("oidc-user@example.com")
    assert created_user.confirmed_at != nil

    # 3. Repeat callback finds existing UserIdentity (no duplicate user)
    assert {:ok, found_user} =
             ExternalAuth.callback(
               :oidc,
               %{"code" => "code-2", "state" => session_params[:state]},
               session_params
             )

    assert found_user.id == created_user.id

    # 4. Named OIDC provider ("corp") works through AuthController
    corp_req = build_conn() |> get("/auth/user/oidc:corp")
    assert corp_req.status == 302
    corp_stored = get_session(corp_req, :oauth_session_params)
    assert corp_stored["provider"] == "corp"
    Agent.update(agent, &Map.put(&1, :nonce, corp_stored["params"][:nonce]))

    # Linking mismatch (different user signed in as linking_user_id) flashes error and redirects
    other_user = AccountsFixtures.user_fixture()

    mismatch_conn =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{
        oauth_session_params: corp_stored,
        linking_user_id: other_user.id,
        return_to: "/settings/account"
      })
      |> get("/auth/user/corp/callback", %{
        "code" => "code-3",
        "state" => corp_stored["params"][:state]
      })

    assert redirected_to(mismatch_conn) == "/settings/account"
    assert Phoenix.Flash.get(mismatch_conn.assigns.flash, :error) =~ "does not match"

    # 5. Unverified email rejected
    Agent.update(agent, &Map.put(&1, :email_verified, false))

    assert {:error, :unverified_email} =
             ExternalAuth.callback(
               :oidc,
               %{"code" => "code-4", "state" => corp_stored["params"][:state]},
               corp_stored["params"]
             )

    # 6. Missing sub rejected
    Agent.update(agent, &(&1 |> Map.put(:email_verified, true) |> Map.put(:sub, "")))

    assert {:error, :missing_uid} =
             ExternalAuth.callback(
               :oidc,
               %{"code" => "code-5", "state" => corp_stored["params"][:state]},
               corp_stored["params"]
             )
  end
end
