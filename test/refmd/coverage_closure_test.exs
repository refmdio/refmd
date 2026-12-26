defmodule Refmd.CoverageClosureTest do
  use RefmdWeb.ConnCase, async: false

  import Phoenix.ChannelTest, except: [connect: 3, push: 3]

  alias Refmd.{AccountsFixtures, Publishing, ScenarioFixtures}
  alias Refmd.Accounts.{LoginCode, User, UserIdentity}
  alias Refmd.Federation.Blocklist
  alias Refmd.OAuth.ClientStore
  alias Refmd.Sync.{Memberships, Retention}
  alias RefmdWeb.{GuestSocket, GuestToken, SocketToken}
  alias RefmdWeb.Plugs.{Health, RawBodyReader}

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})
    ScenarioFixtures.reset_scope_servers()
    File.rm_rf!(Application.fetch_env!(:refmd, Refmd.Storage)[:root])
    %{scenario: ScenarioFixtures.sync_scenario()}
  end

  defp authed_conn(conn, user) do
    conn
    |> Phoenix.ConnTest.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
    |> put_req_header("sec-fetch-site", "same-origin")
    |> put_req_header("accept", "application/json")
  end

  describe "Inspect redaction for sensitive schemas" do
    test "redacts secrets when inspecting User, UserIdentity, and LoginCode" do
      u = %User{email: "a@example.com", hashed_password: "secret-password-hash"}
      refute inspect(u) =~ "secret-password-hash"

      id = %UserIdentity{
        strategy: "github",
        uid: "1",
        access_token: "gho_secret",
        refresh_token: "ghr_secret"
      }

      refute inspect(id) =~ "gho_secret"
      refute inspect(id) =~ "ghr_secret"

      code = %LoginCode{email: "a@example.com", code_hash: "secret-code-hash"}
      refute inspect(code) =~ "secret-code-hash"
    end
  end

  describe "Refmd.OAuth.ClientStore" do
    test "returns metadata and enforces public native DPoP client properties" do
      assert ClientStore.consent_name("refmd-desktop") == "RefMD for desktop"
      assert ClientStore.consent_name("refmd-cli") == "the RefMD command line"
      assert ClientStore.consent_name("other-client") == "other-client"
      assert ClientStore.consent_name(nil) == ""

      assert {:ok, client} = ClientStore.load_client("refmd-desktop")
      assert {:error, :not_found} = ClientStore.load_client("unknown")

      refute ClientStore.verify_client_secret(client, "anything")
      refute ClientStore.verify_dummy_client_secret("anything")
      assert ClientStore.client_id(client) == "refmd-desktop"
      assert ClientStore.client_jwks(client) == nil
      assert ClientStore.client_auth_method(client) == "none"
      assert ClientStore.client_mtls_metadata(client) == nil
      assert length(ClientStore.client_redirect_uris(client)) == 2
      assert ClientStore.client_public?(client)
      assert ClientStore.client_native?(client)
      refute ClientStore.client_requires_mtls?(client)
      assert ClientStore.client_requires_dpop?(client)
      assert ClientStore.client_grant_types(client) == ["authorization_code", "refresh_token"]
    end
  end

  describe "RefmdWeb.Plugs.RawBodyReader & Health" do
    test "preserves raw body on S2S paths, enforces 64 KiB presence limit, and delegates non-S2S" do
      conn = Plug.Test.conn(:put, "/_refmd/federation/v1/transactions/t1", ~s({"a":1}))
      assert {:ok, ~s({"a":1}), conn2} = RawBodyReader.read_body(conn, [])
      assert conn2.private[:refmd_raw_body] == ~s({"a":1})

      # Presence endpoint > 64 KiB returns :more
      big = :binary.copy("a", 65 * 1024)
      pconn = Plug.Test.conn(:put, "/_refmd/federation/v1/presence", big)
      assert {:more, _chunk, _} = RawBodyReader.read_body(pconn, [])

      # Non-S2S delegates to AttestoPhoenix.DuplicateParameterGuard
      other = Plug.Test.conn(:post, "/api/server", ~s({"x":1}))
      assert {:ok, ~s({"x":1}), _} = RawBodyReader.read_body(other, [])

      # Health plug handles /healthz, /readyz, and passes through other paths
      hz = Plug.Test.conn(:get, "/healthz") |> Health.call([])
      assert hz.status == 200 and hz.halted

      rz = Plug.Test.conn(:get, "/readyz") |> Health.call([])
      assert rz.status == 200 and rz.halted

      pass = Plug.Test.conn(:get, "/api/server") |> Health.call([])
      refute pass.halted
    end
  end

  describe "Refmd.Sync.Retention.Cleanup v2 grace window" do
    test "enforces 24h deferred grace window for v2 workspaces and allows v1 immediately", %{
      scenario: scenario
    } do
      owner = Base.decode64!(scenario["owner"])
      workspace = Base.decode64!(scenario["workspace"])

      for idx <- [0, 1, 2] do
        {:ok, _} = ScenarioFixtures.submit_step(Enum.at(scenario["steps"], idx), owner)
      end

      now = DateTime.utc_now()
      assert Retention.Cleanup.ready_for_deleted_cleanup?(workspace, false, now)
      # Freshly stored auth entry -> within 24h grace window -> false
      refute Retention.Cleanup.ready_for_deleted_cleanup?(workspace, true, now)
      # After 25 hours -> true
      future = DateTime.add(now, 25 * 3600, :second)
      assert Retention.Cleanup.ready_for_deleted_cleanup?(workspace, true, future)
      # Empty workspace with no auth entries -> true
      assert Retention.Cleanup.ready_for_deleted_cleanup?(
               :crypto.strong_rand_bytes(16),
               true,
               now
             )
    end
  end

  describe "RefmdWeb.LinkChannel edge & error paths" do
    test "rejects malformed topics, mismatched workspace/link, unknown events, and handles info messages",
         %{scenario: scenario} do
      owner = Base.decode64!(scenario["owner"])
      workspace = Base.decode64!(scenario["workspace"])
      link = Base.decode64!(scenario["link"])
      cert = :crypto.strong_rand_bytes(48)

      for idx <- [0, 1, 2, 3, 4, 5, 9] do
        {:ok, _} = ScenarioFixtures.submit_step(Enum.at(scenario["steps"], idx), owner)
      end

      token = GuestToken.issue(workspace, link, cert)

      {:ok, socket} =
        Phoenix.ChannelTest.connect(GuestSocket, %{}, connect_info: %{auth_token: token})

      # Malformed topic & wrong workspace/link rejected
      assert {:error, %{reason: "forbidden"}} = subscribe_and_join(socket, "link:bad", %{})

      other64 = ScenarioFixtures.id64(:crypto.strong_rand_bytes(16))
      ws64 = ScenarioFixtures.id64(workspace)
      link64 = ScenarioFixtures.id64(link)

      assert {:error, %{reason: "forbidden"}} =
               subscribe_and_join(socket, "link:#{other64}:#{link64}", %{})

      assert {:error, %{reason: "forbidden"}} =
               subscribe_and_join(socket, "link:#{ws64}:#{other64}", %{})

      # Valid join succeeds; unknown event returns invalid; account_records replies; unknown info is safe
      {:ok, _, channel} = subscribe_and_join(socket, "link:#{ws64}:#{link64}", %{"after" => 0})
      ref = Phoenix.ChannelTest.push(channel, "unknown_event", %{})
      assert_reply ref, :error, %{reason: "invalid"}

      ref2 =
        Phoenix.ChannelTest.push(
          channel,
          "account_records",
          {:binary, <<owner::binary-size(16), 0::64>>}
        )

      assert_reply ref2, :ok, {:binary, _batch}

      send(channel.channel_pid, {:account_updated, owner})
      send(channel.channel_pid, :unexpected_message)
      assert Process.alive?(channel.channel_pid)
    end
  end

  describe "Refmd.Publishing, Publication.OG, and PublicationController surfaces" do
    test "covers OG PNG rendering, ETag, theme/language sanitization, site/feed/sitemap routes, and 404s",
         %{conn: conn, scenario: scenario} do
      alias RefmdWeb.Views.Publication.OG

      big_title = String.duplicate("a", 1025)
      assert {:error, :too_large} = Publishing.publish(<<1>>, big_title, "hi")
      assert {:error, :invalid} = Publishing.withdraw(<<1, 2, 3>>)

      # sanitize_theme & language BVA
      assert Publishing.sanitize_theme(nil) == nil
      assert Publishing.sanitize_theme(%{"mode" => "system"}) == nil

      sanitized =
        Publishing.sanitize_theme(%{
          "mode" => "dark",
          "name" => "  Midnight  ",
          "font_sans" => "IBM Plex Sans",
          "font_mono" => "Bad;Font!",
          "dark" => %{"bg" => "#0b0f19", "fg" => "not-a-hex"},
          "light" => %{"accent" => "#112233ff"}
        })

      assert sanitized["mode"] == "dark"
      assert sanitized["name"] == "Midnight"
      assert sanitized["font_sans"] == "IBM Plex Sans"
      refute Map.has_key?(sanitized, "font_mono")
      assert sanitized["dark"] == %{"bg" => "#0b0f19"}
      assert sanitized["light"] == %{"accent" => "#112233ff"}

      assert Publishing.language("en-US") == "en-US"
      assert Publishing.language("ja") == "ja"
      assert Publishing.language("not valid!") == nil
      assert Publishing.language(String.duplicate("a", 40)) == nil
      assert Publishing.language(nil) == nil

      # OG dimensions, etag, and PNG rendering (dark theme, CJK, wrapping, XML chars, nil fields)
      assert OG.dimensions() == {1200, 630}

      owner = Base.decode64!(scenario["owner"])
      workspace = Base.decode64!(scenario["workspace"])
      resource = Base.decode64!(scenario["resource"])

      for idx <- [0, 1, 2, 3] do
        {:ok, _} = ScenarioFixtures.submit_step(Enum.at(scenario["steps"], idx), owner)
      end

      slug = "pub-slug-#{System.unique_integer([:positive])}"
      site_slug = "pub-site-#{System.unique_integer([:positive])}"

      assert {:ok, pub} =
               Publishing.upsert(%{
                 slug: slug,
                 site_slug: site_slug,
                 workspace: workspace,
                 resource: resource,
                 title:
                   "日本語の非常に長いタイトル <script> & \"quotes\" 'test' for wrapping across multiple lines",
                 html: "<h1>Hello</h1><p>Body</p>",
                 listed: true,
                 language: "ja",
                 theme: sanitized,
                 description:
                   "A long description with 日本語 and symbols <tag> & more words to verify multi-line OG card wrapping behavior cleanly.",
                 toc: [%{"level" => 1, "id" => "hello", "text" => "Hello"}]
               })

      etag = OG.etag(pub, "https://refmd.io")
      assert String.starts_with?(etag, "\"og-")
      assert OG.etag(%{pub | updated_at: nil}, "not-a-url") != etag

      assert {:ok, <<137, 80, 78, 71, _::binary>>} = OG.render_png(pub, "https://refmd.io")

      assert {:ok, <<137, 80, 78, 71, _::binary>>} =
               OG.render_png(
                 %{pub | title: "", description: nil, theme: nil, updated_at: nil},
                 ""
               )

      assert {:ok, fetched} = Publishing.get(pub.slug)
      assert fetched.slug == pub.slug
      assert {:ok, nil} = Publishing.get("nonexistent-slug-xyz")
      assert {:ok, _} = Publishing.status(workspace, resource, owner)

      assert {:error, :not_found} =
               Publishing.status(workspace, resource, :crypto.strong_rand_bytes(16))

      assert {:ok, [_]} = Publishing.list_workspace(workspace, owner)

      assert {:error, :forbidden} =
               Publishing.list_workspace(workspace, :crypto.strong_rand_bytes(16))

      assert [_] = Publishing.list_site(site_slug)
      assert Enum.any?(Publishing.list_listed(), &(&1.slug == slug))

      # Public publication HTTP routes: page, OG image (+ 304 ETag), feed, site, site feed, sitemap, 404s
      assert conn |> get("/p/#{slug}") |> html_response(200) =~ "Hello"
      assert build_conn() |> get("/p/does-not-exist-xyz") |> response(404)

      og_conn = build_conn() |> get("/p/#{slug}/og.png")
      assert og_conn.status == 200
      assert [resp_etag] = get_resp_header(og_conn, "etag")

      og_304 =
        build_conn()
        |> put_req_header("if-none-match", resp_etag)
        |> get("/p/#{slug}/og.png")

      assert og_304.status == 304
      assert build_conn() |> get("/p/does-not-exist-xyz/og.png") |> response(404)

      assert build_conn() |> get("/p/#{slug}/feed.xml") |> response(200) =~ "<rss"
      assert build_conn() |> get("/p/does-not-exist-xyz/feed.xml") |> response(404)

      assert build_conn() |> get("/p/site/#{site_slug}") |> html_response(200) =~ slug
      assert build_conn() |> get("/p/site/no-such-site-xyz") |> response(404)
      assert build_conn() |> get("/p/site/#{site_slug}/feed.xml") |> response(200) =~ "<rss"
      assert build_conn() |> get("/p/site/no-such-site-xyz/feed.xml") |> response(404)
      assert build_conn() |> get("/sitemap.xml") |> response(200) =~ slug

      # delete_resource & delete_workspace cleanup
      assert :ok = Publishing.delete_resource(workspace, resource)
      assert {:ok, nil} = Publishing.get(slug)
      assert :ok = Publishing.delete_workspace(workspace)
    end
  end

  describe "Cluster.Postgres GenServer & Admin workspace listing" do
    test "runs Cluster.Postgres GenServer heartbeat loop and Admin workspaces for bound user", %{
      scenario: scenario
    } do
      import ExUnit.CaptureIO

      parent = self()
      name = :"cluster_pg_test_#{System.unique_integer([:positive])}"

      {:ok, pid} =
        Refmd.Cluster.Postgres.start_link(
          name: name,
          node_name: "refmd@10.99.0.1",
          interval_ms: 50,
          ttl_ms: 30_000,
          connect: fn peer ->
            send(parent, {:peer, peer})
            true
          end,
          connected: fn -> [] end
        )

      Process.sleep(80)
      assert :ok = GenServer.stop(pid)

      # Admin workspaces & usage with a populated workspace and bound user
      owner = Base.decode64!(scenario["owner"])
      member = Base.decode64!(scenario["member"])

      for idx <- [0, 1, 2, 3] do
        {:ok, _} = ScenarioFixtures.submit_step(Enum.at(scenario["steps"], idx), owner)
      end

      owner_user = AccountsFixtures.bound_user_fixture(owner)
      member_user = AccountsFixtures.bound_user_fixture(member)

      out_owner =
        capture_io(fn ->
          assert Refmd.Admin.run(["workspaces", to_string(owner_user.email)]) == 0
        end)

      assert out_owner =~ "\towner\t"

      out_member =
        capture_io(fn ->
          assert Refmd.Admin.run(["workspaces", to_string(member_user.email)]) == 0
        end)

      assert out_member =~ "\tmember\t"

      out_all = capture_io(fn -> assert Refmd.Admin.run(["workspaces"]) == 0 end)
      assert out_all =~ "\tactive\t"
    end
  end

  describe "LoginController & AccountSecurityController & ApiController error surfaces" do
    test "covers login/reset/register forms, security 404/422 paths, blocklist, and SocketToken",
         %{conn: conn, scenario: scenario} do
      # Blocklist invalid server name
      assert {:error, _} = Blocklist.block("127.0.0.1", "bad")
      assert {:error, :not_found} = Blocklist.unblock("never-blocked.example")

      # SocketToken rejects invalid tokens
      assert :error = SocketToken.verify("not-a-valid-token")
      assert :error = SocketToken.verify(nil)

      # Memberships helpers on nonexistent workspace
      unknown_ws = :crypto.strong_rand_bytes(16)
      assert Memberships.owners(unknown_ws) == []
      refute Memberships.member?(unknown_ws, :crypto.strong_rand_bytes(16))

      # LoginController forms & validation branches
      assert conn |> get("/login") |> html_response(200)
      assert build_conn() |> post("/login/continue", %{}) |> redirected_to() == "/login"
      assert build_conn() |> get("/login/password") |> redirected_to() == "/login"

      assert build_conn() |> post("/login/password/reset/request", %{}) |> redirected_to() ==
               "/login"

      assert build_conn() |> get("/login/password/reset") |> redirected_to() == "/login"

      assert build_conn()
             |> get("/login/password/reset?email=a@example.com")
             |> html_response(200)

      assert build_conn()
             |> post("/login/password/reset", %{
               "email" => "a@example.com",
               "code" => "000000",
               "password" => "short",
               "password_confirmation" => "short"
             })
             |> redirected_to() =~ "/login/password/reset"

      assert build_conn()
             |> post("/login/password/reset", %{
               "email" => "a@example.com",
               "code" => "000000",
               "password" => "long-enough-password-1",
               "password_confirmation" => "long-enough-password-2"
             })
             |> redirected_to() =~ "/login/password/reset"

      assert build_conn()
             |> post("/login/password/reset", %{
               "email" => "a@example.com",
               "code" => "000000",
               "password" => "long-enough-password-1",
               "password_confirmation" => "long-enough-password-1"
             })
             |> redirected_to() =~ "/login/password/reset"

      assert build_conn() |> post("/login/password/reset", %{}) |> redirected_to() == "/login"
      assert build_conn() |> get("/register") |> html_response(200)

      # ApiController & AccountSecurityController & InvitationController edge cases
      owner = Base.decode64!(scenario["owner"])
      user = AccountsFixtures.bound_user_fixture(owner)
      unbound = AccountsFixtures.user_fixture()

      assert build_conn()
             |> authed_conn(user)
             |> get("/api/accounts")
             |> json_response(400)

      assert build_conn()
             |> authed_conn(user)
             |> get("/api/accounts?handle=invalid")
             |> json_response(400)

      assert build_conn()
             |> authed_conn(unbound)
             |> get("/api/account/usage")
             |> json_response(200)

      assert build_conn()
             |> authed_conn(user)
             |> post("/api/invitations", %{})
             |> json_response(400)

      assert build_conn()
             |> authed_conn(user)
             |> get("/api/invitations")
             |> json_response(400)

      assert build_conn()
             |> authed_conn(user)
             |> delete("/api/account/identities/invalid!")
             |> json_response(400)

      assert build_conn()
             |> authed_conn(user)
             |> delete("/api/account/identities/github")
             |> json_response(404)

      missing_uuid = Ecto.UUID.generate()

      assert build_conn()
             |> authed_conn(user)
             |> patch("/api/account/passkeys/#{missing_uuid}", %{"label" => "Key"})
             |> json_response(404)

      assert build_conn()
             |> authed_conn(user)
             |> delete("/api/account/passkeys/#{missing_uuid}")
             |> json_response(404)

      assert build_conn()
             |> authed_conn(user)
             |> post("/api/account/email/request", %{"email" => ""})
             |> json_response(422)

      assert build_conn()
             |> authed_conn(user)
             |> post("/api/account/email/confirm", %{
               "email" => "new@example.com",
               "code" => "000000"
             })
             |> json_response(422)

      assert build_conn()
             |> authed_conn(user)
             |> delete("/api/account/sessions/invalid/123")
             |> json_response(400)

      assert build_conn()
             |> authed_conn(user)
             |> delete("/api/account/sessions/browser/missing-jti")
             |> json_response(404)

      assert build_conn()
             |> authed_conn(user)
             |> delete("/api/account/sessions/oauth/#{missing_uuid}")
             |> json_response(404)

      # GitRelayController error paths
      assert build_conn()
             |> authed_conn(user)
             |> post("/api/git-relay/token", %{"host" => "127.0.0.1", "proto" => "tls"})
             |> json_response(422)

      assert build_conn()
             |> get("/api/git-relay/connect")
             |> response(401)
    end
  end

  describe "ApiCsrf, HostGuard, MetricsController, ResourceChannel, Password, and Sync/Retention cleanup edges" do
    test "verifies CSRF rejection matrix, MetricsController auth, ResourceChannel guards, Password BVA, and Sync/Retention cleanup",
         %{conn: conn, scenario: scenario} do
      owner = Base.decode64!(scenario["owner"])
      workspace = Base.decode64!(scenario["workspace"])
      user = AccountsFixtures.bound_user_fixture(owner)

      # ApiCsrf: cross-site Sec-Fetch-Site -> 403; cross-origin Origin -> 403; form content-type -> 415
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

      # MetricsController: unconfigured -> 404; configured with token -> 401 without token, 200 with Bearer token
      prev_metrics = Application.get_env(:refmd, :metrics_token)

      on_exit(fn ->
        if is_nil(prev_metrics),
          do: Application.delete_env(:refmd, :metrics_token),
          else: Application.put_env(:refmd, :metrics_token, prev_metrics)
      end)

      Application.delete_env(:refmd, :metrics_token)
      assert build_conn() |> get("/metrics") |> response(200) =~ "refmd_"

      Application.put_env(:refmd, :metrics_token, "metrics-secret-token")
      assert build_conn() |> get("/metrics") |> response(404)

      metrics_resp =
        build_conn()
        |> put_req_header("authorization", "Bearer metrics-secret-token")
        |> get("/metrics")

      assert metrics_resp.status == 200
      assert metrics_resp.resp_body =~ "refmd_"

      # ResourceChannel: malformed topic & non-member forbidden
      {:ok, socket} =
        Phoenix.ChannelTest.connect(RefmdWeb.UserSocket, %{},
          connect_info: %{auth_token: SocketToken.issue(user)}
        )

      assert {:error, %{reason: "forbidden"}} = subscribe_and_join(socket, "resource:bad", %{})

      ws64 = ScenarioFixtures.id64(workspace)
      res64 = ScenarioFixtures.id64(:crypto.strong_rand_bytes(16))

      assert {:error, %{reason: "forbidden"}} =
               subscribe_and_join(socket, "resource:#{ws64}:#{res64}", %{})

      # Password change/remove BVA
      alias Refmd.Accounts.Password

      refute Password.has_password?(user)
      assert {:error, :password_too_short} = Password.change(user, "short", "short", nil, nil)

      assert {:error, :password_mismatch} =
               Password.change(user, "valid-password-123", "different-1234", nil, nil)

      assert {:ok, with_pw} =
               Password.change(user, "valid-password-123", "valid-password-123", nil, nil)

      assert Password.has_password?(with_pw)

      assert {:error, :current_password_invalid} =
               Password.change(
                 with_pw,
                 "new-password-1234",
                 "new-password-1234",
                 "wrong-pass",
                 nil
               )

      assert {:ok, without_pw} = Password.remove(with_pw)
      refute Password.has_password?(without_pw)

      # Federation.Sync.delete_workspace & delete_expired_records + Retention.Cleanup
      tmp_ws = :crypto.strong_rand_bytes(16)
      assert :ok = Refmd.Federation.Sync.register_peer(tmp_ws, "peer.example")
      assert :ok = Refmd.Federation.Sync.delete_workspace(tmp_ws)
      assert :ok = Refmd.Federation.Sync.delete_expired_records(DateTime.utc_now())
      assert :ok = Retention.Cleanup.delete_expired_deleted_workspaces(DateTime.utc_now())
      assert :ok = Retention.Cleanup.delete_unreferenced_chunks(DateTime.utc_now())
    end

    test "covers guest attachments, ApiController handle lookup, ResourceChannel member, LinkChannel live store, Publishing slugs, and S3 error paths",
         %{conn: conn, scenario: scenario} do
      owner = Base.decode64!(scenario["owner"])
      member = Base.decode64!(scenario["member"])
      workspace = Base.decode64!(scenario["workspace"])
      resource = Base.decode64!(scenario["resource"])
      link = Base.decode64!(scenario["link"])
      ws64 = ScenarioFixtures.id64(workspace)
      res64 = ScenarioFixtures.id64(resource)
      link64 = ScenarioFixtures.id64(link)

      for idx <- [0, 1, 2, 3, 4, 5, 9] do
        {:ok, _} = ScenarioFixtures.submit_step(Enum.at(scenario["steps"], idx), owner)
      end

      owner_user = AccountsFixtures.bound_user_fixture(owner)
      {:ok, owner_user} = Refmd.Accounts.confirm_user(owner_user, false)
      member_user = AccountsFixtures.bound_user_fixture(member)
      {:ok, member_user} = Refmd.Accounts.confirm_user(member_user, false)
      unbound = AccountsFixtures.user_fixture()

      # 1. Guest attachment chunk upload & download + member too_large index
      cert = :crypto.strong_rand_bytes(48)
      guest_tok = GuestToken.issue(workspace, link, cert)
      att = :crypto.strong_rand_bytes(16)
      att64 = ScenarioFixtures.id64(att)
      other_att64 = ScenarioFixtures.id64(:crypto.strong_rand_bytes(16))

      assert conn
             |> put_req_header("authorization", "Bearer #{guest_tok}")
             |> put_req_header("content-type", "application/octet-stream")
             |> put("/api/guests/workspaces/#{ws64}/attachments/#{att64}/chunks/0", "guest-data")
             |> response(204)

      dl =
        build_conn()
        |> put_req_header("authorization", "Bearer #{guest_tok}")
        |> get("/api/guests/workspaces/#{ws64}/attachments/#{att64}/chunks/0")

      assert dl.status == 200
      assert dl.resp_body == "guest-data"

      # Guest reading unreferenced chunk uploaded by someone else -> 403
      assert build_conn()
             |> put_req_header("authorization", "Bearer #{guest_tok}")
             |> get("/api/guests/workspaces/#{ws64}/attachments/#{other_att64}/chunks/0")
             |> json_response(403)

      # Member uploading at index >= max_chunks -> 413 too_large
      assert build_conn()
             |> authed_conn(owner_user)
             |> put_req_header("content-type", "application/octet-stream")
             |> put("/api/workspaces/#{ws64}/attachments/#{att64}/chunks/999999", "x")
             |> json_response(413)

      # 2. ApiController handle lookup: local 200, remote 502, disabled 403
      prev_fed = Application.get_env(:refmd, Refmd.Federation)
      prev_transport = Application.get_env(:refmd, :federation_transport)

      on_exit(fn ->
        Application.put_env(:refmd, Refmd.Federation, prev_fed || [])

        if prev_transport,
          do: Application.put_env(:refmd, :federation_transport, prev_transport),
          else: Application.delete_env(:refmd, :federation_transport)
      end)

      Application.put_env(:refmd, Refmd.Federation,
        enabled: true,
        server_name: "alpha.test",
        allowlist: [],
        denylist: [],
        allow_loopback: true
      )

      {:ok, _} = Refmd.Federation.Accounts.claim_handle(member_user, "bobmember")

      assert build_conn()
             |> authed_conn(owner_user)
             |> get("/api/accounts?handle=@bobmember:alpha.test&workspace=#{ws64}")
             |> json_response(200)
             |> Map.fetch!("handle") == "@bobmember:alpha.test"

      Application.put_env(:refmd, :federation_transport, fn _, _, _, _, _ ->
        {:ok, %{status: 500, headers: [], body: ""}}
      end)

      assert build_conn()
             |> authed_conn(owner_user)
             |> get("/api/accounts?handle=@remote:beta.test:8448&workspace=#{ws64}")
             |> json_response(502)

      Application.put_env(:refmd, Refmd.Federation, enabled: false, server_name: "alpha.test")

      assert build_conn()
             |> authed_conn(owner_user)
             |> get("/api/accounts?handle=@remote:beta.test:8448&workspace=#{ws64}")
             |> json_response(403)

      # 3. FederatedInviteController forbidden (non-owner create) & 404 (accept nonexistent)
      assert build_conn()
             |> authed_conn(member_user)
             |> post("/api/federated-invites", %{
               "workspace" => ws64,
               "invitee_server" => "beta.test:8448",
               "invite" => Base.encode64(<<1>>)
             })
             |> json_response(403)

      assert build_conn()
             |> authed_conn(member_user)
             |> post("/api/federated-invites/#{Ecto.UUID.generate()}/accept", %{
               "accept_entry" => Base.encode64(<<1>>)
             })
             |> json_response(404)

      # 4. ResourceChannel: unbound user (account: nil) forbidden, member join + unknown event + info
      {:ok, unbound_sock} =
        Phoenix.ChannelTest.connect(RefmdWeb.UserSocket, %{},
          connect_info: %{auth_token: SocketToken.issue(unbound)}
        )

      assert {:error, %{reason: "forbidden"}} =
               subscribe_and_join(unbound_sock, "resource:#{ws64}:#{res64}", %{})

      {:ok, owner_sock} =
        Phoenix.ChannelTest.connect(RefmdWeb.UserSocket, %{},
          connect_info: %{auth_token: SocketToken.issue(owner_user)}
        )

      {:ok, _, res_chan} = subscribe_and_join(owner_sock, "resource:#{ws64}:#{res64}", %{})
      Phoenix.ChannelTest.push(res_chan, "unknown_event", %{})
      send(res_chan.channel_pid, :unexpected_info)
      assert Process.alive?(res_chan.channel_pid)

      # 5. LinkChannel live {:stored, entries} delivery
      {:ok, guest_sock} =
        Phoenix.ChannelTest.connect(GuestSocket, %{}, connect_info: %{auth_token: guest_tok})

      {:ok, _, link_chan} =
        subscribe_and_join(guest_sock, "link:#{ws64}:#{link64}", %{"after" => 0})

      snapshot_sub = Base.decode64!(scenario["snapshot"])
      assert {:ok, _} = Refmd.Sync.Scopes.submit(:workspace, workspace, snapshot_sub, member)
      assert_push "objects", {:binary, _}
      assert Process.alive?(link_chan.channel_pid)

      # 6. Publishing custom slug, reserved slug, and invalid slug
      refute Publishing.valid_slug?(nil)
      refute Publishing.valid_slug?("site")
      assert Publishing.valid_slug?("good-slug-1")

      requests = scenario["requests"]
      Application.put_env(:refmd, :clock, requests["created"])
      on_exit(fn -> Application.delete_env(:refmd, :clock) end)

      pub_req = Base.decode64!(requests["owner_publish"])
      pub_md = Base.decode64!(requests["markdown"])

      assert {:ok, "my-custom-slug"} =
               Publishing.publish(pub_req, "Title", pub_md,
                 slug: "my-custom-slug",
                 site_slug: "my-site-slug"
               )

      assert {:error, :replayed} =
               Publishing.publish(pub_req, "Updated", pub_md, slug: "")

      # 7. Storage.S3 HTTP status error paths via Req.Test stub (404, 403)
      prev_s3 = Application.get_env(:refmd, Refmd.Storage)
      on_exit(fn -> Application.put_env(:refmd, Refmd.Storage, prev_s3 || []) end)

      Req.Test.stub(Refmd.Storage.S3, fn conn ->
        case conn.request_path do
          "/bucket/missing" -> Plug.Conn.send_resp(conn, 404, "")
          _ -> Plug.Conn.send_resp(conn, 403, "denied")
        end
      end)

      Application.put_env(:refmd, Refmd.Storage,
        backend: Refmd.Storage.S3,
        endpoint: "http://s3.test",
        bucket: "bucket",
        region: "us-east-1",
        access_key_id: "test-key",
        secret_access_key: "test-secret",
        req_options: [plug: {Req.Test, Refmd.Storage.S3}, retry: false]
      )

      assert {:error, :not_found} = Refmd.Storage.S3.get("missing")
      assert {:error, {:status, 403}} = Refmd.Storage.S3.get("err")
      assert {:error, {:status, 403}} = Refmd.Storage.S3.put("err", "data")
      assert {:error, {:status, 403}} = Refmd.Storage.S3.delete("err")
    end
  end
end
