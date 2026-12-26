defmodule Refmd.ExternalAuthAndClosureTest do
  use RefmdWeb.ConnCase, async: false

  alias Refmd.Accounts.ExternalAuth
  alias Refmd.Federation.{Config, HttpClient, ServerKeyStore}
  alias Refmd.{AccountsFixtures, Protocol, ScenarioFixtures}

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
    ScenarioFixtures.reset_scope_servers()

    prev =
      for key <- [
            Refmd.Accounts,
            :oidc,
            :oidc_providers,
            :github,
            Refmd.Federation,
            :federation_transport
          ],
          into: %{} do
        {key, Application.get_env(:refmd, key)}
      end

    on_exit(fn ->
      for {key, val} <- prev do
        if is_nil(val),
          do: Application.delete_env(:refmd, key),
          else: Application.put_env(:refmd, key, val)
      end

      HttpClient.clear_caches()
      ServerKeyStore.clear_cache()
      RefmdWeb.Plugs.S2sAuth.clear_nonces()
    end)

    :ok
  end

  defp authed_conn(conn, user) do
    conn
    |> Phoenix.ConnTest.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
    |> put_req_header("sec-fetch-site", "same-origin")
    |> put_req_header("accept", "application/json")
  end

  describe "ExternalAuth & AuthController end-to-end OIDC callback lifecycle" do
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

  describe "PageController web_preload_assets with generated entry.js" do
    test "resolves and caches modulepreloads and wasm_preloads from entry.js", %{conn: conn} do
      root = Rekindle.Phoenix.public_root(:refmd)
      gen = String.duplicate("a", 32)
      gen_dir = Path.join([root, "web", gen])
      entry_path = Path.join(root, "entry.js")

      had_entry? = File.exists?(entry_path)
      prev_entry = if had_entry?, do: File.read!(entry_path)

      File.mkdir_p!(gen_dir)
      File.write!(entry_path, "// Rekindle generation: #{gen}\nexport {};\n")
      File.write!(Path.join(gen_dir, "app.js"), "export {};")
      File.write!(Path.join(gen_dir, "main_bg.wasm"), <<0, 97, 115, 109>>)

      on_exit(fn ->
        File.rm_rf!(gen_dir)

        if had_entry? do
          File.write!(entry_path, prev_entry)
        else
          File.rm(entry_path)
        end

        :persistent_term.erase({RefmdWeb.PageController, :web_preload_assets})
      end)

      :persistent_term.erase({RefmdWeb.PageController, :web_preload_assets})

      # First request resolves and caches; second hits persistent_term cache
      html1 = conn |> get("/") |> html_response(200)
      assert html1 =~ "web/#{gen}/app.js"
      assert html1 =~ "web/#{gen}/main_bg.wasm"

      html2 = build_conn() |> get("/") |> html_response(200)
      assert html2 =~ "web/#{gen}/app.js"
    end
  end

  describe "HttpClient circuit breaker, ApiController lookup, PublicationController & InvitationController APIs" do
    test "exercises circuit breaker, S2S error paths, ApiController lookup, and controller 400/403/404 branches",
         %{conn: conn} do
      decoded = ScenarioFixtures.decoded_sync_scenario()

      %{owner: owner, member: member, workspace: workspace, resource: resource, steps: steps} =
        decoded

      for idx <- [0, 1, 2, 3] do
        {:ok, _} = ScenarioFixtures.submit_step(Enum.at(steps, idx), owner)
      end

      owner_user = AccountsFixtures.bound_user_fixture(owner)
      {:ok, owner_user} = Refmd.Accounts.confirm_user(owner_user, false)
      member_user = AccountsFixtures.bound_user_fixture(member)
      {:ok, member_user} = Refmd.Accounts.confirm_user(member_user, false)

      Application.put_env(:refmd, Refmd.Federation,
        enabled: true,
        server_name: "alpha.test",
        allowlist: [],
        denylist: [],
        allow_loopback: true
      )

      # HttpClient circuit breaker: 5 consecutive failures open circuit
      Application.put_env(:refmd, :federation_transport, fn _, _, _, _, _ ->
        {:error, :econnrefused}
      end)

      for _ <- 1..5 do
        assert {:error, :econnrefused} =
                 HttpClient.unsigned_get("flaky.test:8448", "/_refmd/key/v1/server")
      end

      assert {:error, :circuit_open} =
               HttpClient.unsigned_get("flaky.test:8448", "/_refmd/key/v1/server")

      assert {:error, :invalid_server_name} = HttpClient.resolve_server_target("127.0.0.1")

      # ApiController: socket_token, sign_out_everywhere, lookup_account by email & handle
      assert conn
             |> authed_conn(owner_user)
             |> post("/api/socket-token")
             |> json_response(200)
             |> Map.has_key?("token")

      ws64 = ScenarioFixtures.id64(workspace)

      assert build_conn()
             |> authed_conn(owner_user)
             |> get(
               "/api/accounts?email=#{URI.encode_www_form(to_string(member_user.email))}&workspace=#{ws64}"
             )
             |> json_response(200)
             |> Map.has_key?("account")

      assert build_conn()
             |> authed_conn(owner_user)
             |> get("/api/accounts?email=missing@example.com&workspace=#{ws64}")
             |> json_response(404)

      assert build_conn()
             |> authed_conn(owner_user)
             |> get("/api/accounts?handle=@missing:alpha.test&workspace=#{ws64}")
             |> json_response(404)

      assert build_conn()
             |> authed_conn(owner_user)
             |> get("/api/accounts?handle=bad-handle&workspace=#{ws64}")
             |> json_response(400)

      # PublicationController API error paths
      res64 = ScenarioFixtures.id64(resource)

      assert build_conn()
             |> authed_conn(owner_user)
             |> post("/api/publications", %{})
             |> json_response(400)

      assert build_conn()
             |> authed_conn(owner_user)
             |> post("/api/publications/withdraw", %{})
             |> json_response(400)

      assert build_conn()
             |> authed_conn(owner_user)
             |> post("/api/publications/status", %{})
             |> json_response(400)

      assert build_conn()
             |> authed_conn(owner_user)
             |> post("/api/publications/status", %{"workspace" => ws64, "resource" => res64})
             |> json_response(404)

      assert build_conn()
             |> authed_conn(owner_user)
             |> get("/api/workspaces/#{ws64}/publications")
             |> json_response(200) == %{"publications" => []}

      assert build_conn()
             |> authed_conn(owner_user)
             |> get("/api/workspaces/bad-ws/publications")
             |> json_response(400)

      # InvitationController error paths
      assert build_conn()
             |> authed_conn(owner_user)
             |> get("/api/account/invitations")
             |> json_response(200) == %{"invitations" => []}

      assert build_conn()
             |> authed_conn(owner_user)
             |> post("/api/account/invitations/#{Ecto.UUID.generate()}/decline")
             |> json_response(404)

      assert build_conn()
             |> authed_conn(owner_user)
             |> post("/api/invitations/resend", %{})
             |> json_response(400)

      # LoginController email_code-only continue, code_form missing email, logout
      Application.put_env(:refmd, Refmd.Accounts, login_methods: [:email_code])

      assert build_conn()
             |> post("/login/continue", %{"email" => "someone@example.com"})
             |> redirected_to() =~ "/login/code"

      assert build_conn() |> get("/login/code") |> redirected_to() == "/login"
      assert build_conn() |> post("/logout") |> redirected_to() == "/login"

      # FederationController extra error paths (400/403/404)
      {:ok, seed, _pk} = Protocol.s2s_generate_signing_key()
      valid_until = Refmd.Clock.now_ms() + 86_400_000

      {:ok, doc} =
        Protocol.server_key_document_sign(seed, "delta.test:8448", "k1", valid_until, [], [])

      {:ok, _} = ServerKeyStore.ingest_remote_document("delta.test:8448", doc)

      sign = fn method, path, body ->
        ts = Refmd.Clock.now_ms()
        nonce = :crypto.strong_rand_bytes(16)

        {:ok, sig} =
          Protocol.s2s_sign_request(
            seed,
            "k1",
            "delta.test:8448",
            Config.server_name(),
            String.upcase(to_string(method)),
            path,
            ts,
            nonce,
            body
          )

        header =
          ~s(Refmd-S2S origin="delta.test:8448",key_id="k1",ts="#{ts}",nonce="#{Base.url_encode64(nonce, padding: false)}",sig="#{Base.url_encode64(sig, padding: false)}")

        build_conn()
        |> put_req_header("authorization", header)
        |> put_req_header("accept", "application/json")
      end

      assert sign.(:get, "/_refmd/federation/v1/accounts/resolve", "")
             |> get("/_refmd/federation/v1/accounts/resolve")
             |> json_response(400)

      assert sign.(:get, "/_refmd/federation/v1/accounts/resolve?handle=@ghost:alpha.test", "")
             |> get("/_refmd/federation/v1/accounts/resolve?handle=@ghost:alpha.test")
             |> json_response(404)

      assert sign.(:get, "/_refmd/federation/v1/accounts/bad-id/records", "")
             |> get("/_refmd/federation/v1/accounts/bad-id/records")
             |> json_response(404)

      # Unauthorized peer on missing & state & attachment chunk -> 403
      assert sign.(:post, "/_refmd/federation/v1/workspaces/#{ws64}/missing", "{}")
             |> put_req_header("content-type", "application/json")
             |> post("/_refmd/federation/v1/workspaces/#{ws64}/missing", "{}")
             |> json_response(403)

      assert sign.(:get, "/_refmd/federation/v1/workspaces/#{ws64}/state", "")
             |> get("/_refmd/federation/v1/workspaces/#{ws64}/state")
             |> json_response(403)

      assert sign.(:put, "/_refmd/federation/v1/presence", "{}")
             |> put_req_header("content-type", "application/json")
             |> put("/_refmd/federation/v1/presence", "{}")
             |> json_response(400)
    end
  end

  describe "Blocklist reload, GitRelay disabled/origin, AppSecurity CSP, Retention Oban worker, ServerKeyStore proactive rotation, and ScopeServer/Invites edges" do
    test "covers remaining operational, security, and retention paths", %{conn: conn} do
      import Ecto.Query

      prev_git = Application.get_env(:refmd, :git_relay)
      on_exit(fn -> Application.put_env(:refmd, :git_relay, prev_git || []) end)

      # 1. Blocklist reload prunes stale ETS entries & refreshes from DB
      {:ok, _} = Refmd.Federation.Blocklist.block("prune-me.example", "test")
      assert "prune-me.example" in Refmd.Federation.Blocklist.servers()

      Refmd.Repo.delete_all(
        from(e in Refmd.Federation.Blocklist.Entry, where: e.server_name == "prune-me.example")
      )

      assert :ok = Refmd.Federation.Blocklist.reload()
      refute "prune-me.example" in Refmd.Federation.Blocklist.servers()

      # 2. GitRelayController disabled (404), external URL, cross-origin (403), subprotocol bad token (401)
      user = AccountsFixtures.user_fixture()

      Application.put_env(:refmd, :git_relay, enabled: false)

      assert conn
             |> authed_conn(user)
             |> post("/api/git-relay/token", %{"host" => "github.com", "proto" => "tls"})
             |> json_response(404)

      assert build_conn() |> get("/api/git-relay/connect") |> json_response(404)

      Application.put_env(:refmd, :git_relay,
        enabled: true,
        url: "wss://relay.example:8443/ws"
      )

      resp =
        build_conn()
        |> authed_conn(user)
        |> post("/api/git-relay/token", %{"host" => "github.com", "proto" => "tls"})
        |> json_response(200)

      assert resp["url"] == "wss://relay.example:8443/ws"

      assert build_conn()
             |> put_req_header("origin", "https://evil.example")
             |> put_req_header("sec-websocket-protocol", "refmd-git-relay.badtoken")
             |> get("/api/git-relay/connect")
             |> json_response(403)

      assert build_conn()
             |> put_req_header("sec-websocket-protocol", "refmd-git-relay.badtoken")
             |> get("/api/git-relay/connect")
             |> json_response(403)

      # 3. AppSecurity CSP includes external relay URL and handles HTTPS scheme
      csp_conn =
        Plug.Test.conn(:get, "/")
        |> Map.put(:scheme, :https)
        |> Map.put(:port, 443)
        |> RefmdWeb.Plugs.AppSecurity.call([])

      [csp] = get_resp_header(csp_conn, "content-security-policy")
      assert csp =~ "wss://relay.example:8443"
      assert csp =~ "wss://www.example.com"

      # 4. Retention Oban worker & period clamping
      assert Refmd.Sync.Retention.period(:trash_days, 0) == 1
      assert Refmd.Sync.Retention.period(:trash_days, 10_000) == 365
      assert Refmd.Sync.Retention.period(:history_days, 0) == 1
      assert Refmd.Sync.Retention.period(:history_days, 100_000) == 3650

      ws = :crypto.strong_rand_bytes(16)
      assert :ok = Refmd.Sync.Retention.schedule_deleted_workspace_cleanup(ws, 0)

      assert :ok =
               Refmd.Sync.Retention.perform(%Oban.Job{
                 args: %{
                   "action" => "cleanup_deleted_workspace",
                   "workspace" => ScenarioFixtures.id64(ws)
                 }
               })

      assert :ok =
               Refmd.Sync.Retention.perform(%Oban.Job{
                 args: %{"action" => "cleanup_deleted_workspace", "workspace" => "not-valid-b64!"}
               })

      assert :ok = Refmd.Sync.Retention.perform(%Oban.Job{args: %{}})

      # 5. ServerKeyStore proactive rotation when active key is within 24h of expiry
      Application.put_env(:refmd, Refmd.Federation, enabled: true, server_name: "alpha.test")
      assert {:ok, key1} = ServerKeyStore.local_active_key()
      soon = DateTime.add(DateTime.utc_now(), 3600, :second)

      from(k in "server_signing_keys", where: k.key_id == ^key1.key_id)
      |> Refmd.Repo.update_all(set: [valid_until: soon])

      ServerKeyStore.clear_cache()
      assert {:ok, key2} = ServerKeyStore.local_active_key()
      assert key2.key_id != key1.key_id
      assert {:ok, _doc} = ServerKeyStore.local_key_document()

      # FederationKeyController when disabled -> 404
      Application.put_env(:refmd, Refmd.Federation, enabled: false, server_name: "alpha.test")
      assert build_conn() |> get("/_refmd/key/v1/server") |> json_response(404)

      # 6. Scopes & Invites edge paths
      decoded = ScenarioFixtures.decoded_sync_scenario()
      %{owner: owner, member: member, workspace: scenario_ws, steps: steps} = decoded

      for idx <- [0, 1, 2, 3] do
        {:ok, _} = ScenarioFixtures.submit_step(Enum.at(steps, idx), owner)
      end

      assert {:ok, nil} = Refmd.Sync.Scopes.view(:workspace, :crypto.strong_rand_bytes(16))

      # Trigger idle :timeout on ScopeServer to exercise checkpoint & graceful shutdown
      [{pid, _}] = Registry.lookup(Refmd.Sync.Registry, {:workspace, scenario_ws})
      ref = Process.monitor(pid)
      send(pid, :timeout)
      assert_receive {:DOWN, ^ref, :process, ^pid, :normal}

      # Invites.receive_invite with valid non-local account records exercises build_temp_account_view
      member_recs = Refmd.Federation.Accounts.export_account_records_b64(member)

      assert {:error, :invalid} =
               Refmd.Federation.Invites.receive_invite("beta.test:8448", scenario_ws, %{
                 "invite" => Base.encode64(<<1, 2, 3>>),
                 "inviter_account" => ScenarioFixtures.id64(member),
                 "inviter_records" => member_recs
               })

      assert {:error, :forbidden} =
               Refmd.Federation.Invites.send_invite(
                 owner,
                 :crypto.strong_rand_bytes(16),
                 "beta.test:8448",
                 <<1, 2, 3>>
               )
    end
  end
end
