defmodule Refmd.AccountsOauthAdminClusterTest do
  use RefmdWeb.ConnCase, async: false

  import ExUnit.CaptureIO

  alias Refmd.Accounts.{Config, ExternalAuth, Methods, UserIdentity}
  alias Refmd.{Accounts, AccountsFixtures, Admin, Cluster, Repo, ScenarioFixtures}
  alias Refmd.OAuth.PrincipalStore

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})
    ScenarioFixtures.reset_scope_servers()

    prev_auth = Application.get_env(:refmd, Refmd.Accounts)
    prev_github = Application.get_env(:refmd, :github)
    prev_oidc = Application.get_env(:refmd, :oidc)
    prev_oidc_providers = Application.get_env(:refmd, :oidc_providers)
    prev_cluster_strat = Application.get_env(:refmd, :cluster_strategy)
    prev_dns = Application.get_env(:refmd, :dns_cluster_query)
    prev_web = Application.get_env(:refmd, :web_client_enabled)

    on_exit(fn ->
      for {key, val} <- [
            {Refmd.Accounts, prev_auth},
            {:github, prev_github},
            {:oidc, prev_oidc},
            {:oidc_providers, prev_oidc_providers},
            {:cluster_strategy, prev_cluster_strat},
            {:dns_cluster_query, prev_dns},
            {:web_client_enabled, prev_web}
          ] do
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

  describe "Refmd.Accounts.ExternalAuth & RefmdWeb.AuthController" do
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
  end

  describe "Refmd.Accounts.Methods lockout protection & unlink matrix" do
    test "protects against removing last enabled method and unlinks valid identities" do
      user = AccountsFixtures.user_fixture()

      Repo.insert!(%UserIdentity{
        user_id: user.id,
        strategy: "github",
        uid: "gh-100"
      })

      Repo.insert!(%UserIdentity{
        user_id: user.id,
        strategy: "oidc:corp",
        uid: "corp-200"
      })

      assert Methods.linked_providers(user) == ["github", "oidc:corp"]

      # Only github enabled -> removing github is blocked (:last_method)
      Application.put_env(:refmd, Refmd.Accounts, login_methods: [:github])

      Application.put_env(:refmd, :github,
        client_id: "c",
        client_secret: "s",
        redirect_uri: "http://localhost/cb"
      )

      Application.delete_env(:refmd, :oidc)
      Application.delete_env(:refmd, :oidc_providers)

      assert {:error, :last_method} = Methods.can_remove_method?(user, {:identity, "github"})
      assert {:error, :last_method} = Methods.unlink_provider(user, "github")

      # Enable both github and oidc:corp -> unlinking github succeeds, then oidc:corp is last
      Application.put_env(:refmd, Refmd.Accounts, login_methods: [:github, :oidc])

      Application.put_env(:refmd, :oidc_providers, %{
        "corp" => %{
          client_id: "c",
          client_secret: "s",
          base_url: "https://idp.example",
          redirect_uri: "http://localhost/cb"
        }
      })

      assert :ok = Methods.can_remove_method?(user, {:identity, "github"})
      assert :ok = Methods.unlink_provider(user, "github")
      assert {:error, :not_found} = Methods.unlink_provider(user, "github")
      assert {:error, :last_method} = Methods.unlink_provider(user, "oidc:corp")

      # Invalid provider strings rejected
      assert {:error, :invalid} = Methods.unlink_provider(user, "invalid_provider")
      assert {:error, :invalid} = Methods.unlink_provider(user, "oidc:INVALID!")
      assert {:error, :invalid} = Methods.unlink_provider(user, nil)

      # Delegated Config readers
      assert is_list(Methods.enabled())
      assert Methods.enabled?(:github)
      assert Config.registration() == Methods.registration()
    end
  end

  describe "Refmd.OAuth.PrincipalStore" do
    test "encodes/decodes subjects, builds principals, and enforces disabled/revoked refresh rules" do
      user = AccountsFixtures.user_fixture()
      sub = PrincipalStore.subject(user.id)
      assert sub == "usr_" <> user.id
      assert {:ok, user.id} == PrincipalStore.user_id(sub)
      assert :error == PrincipalStore.user_id("bad_prefix")
      assert [%Attesto.PrincipalKind{sub_prefix: "usr_"}] = PrincipalStore.principal_kinds()

      assert {:ok, loaded} = PrincipalStore.load_principal(sub)
      assert loaded.id == user.id
      assert {:error, :not_found} = PrincipalStore.load_principal("usr_" <> Ecto.UUID.generate())

      assert %{kind: "user", sub: ^sub, scopes: ["read"]} =
               PrincipalStore.build_principal(%{}, sub, ["read"])

      assert {:error, :access_denied} =
               PrincipalStore.build_principal(%{}, "usr_" <> Ecto.UUID.generate(), ["read"])

      # Active user refresh succeeds
      now_sec = System.system_time(:second)

      assert %{kind: "user", sub: ^sub, scopes: ["read"]} =
               PrincipalStore.build_refresh_principal(%{}, %{
                 subject: sub,
                 scope: ["read"],
                 auth_time: now_sec
               })

      # Sign out everywhere revokes refresh for grants issued earlier
      {:ok, _} = Accounts.SignOut.everywhere(user)

      assert {:error, :invalid_grant} =
               PrincipalStore.build_refresh_principal(%{}, %{
                 subject: sub,
                 scope: ["read"],
                 auth_time: now_sec - 10
               })

      # Disabled user cannot refresh
      user2 = AccountsFixtures.user_fixture()
      {:ok, _} = Accounts.disable_user(user2)

      assert {:error, :invalid_grant} =
               PrincipalStore.build_refresh_principal(%{}, %{
                 subject: PrincipalStore.subject(user2.id),
                 scope: ["read"],
                 auth_time: now_sec
               })
    end
  end

  describe "Refmd.Admin CLI subcommands" do
    test "exercises user, workspace, usage, retention, and federation CLI commands" do
      email = "admin-cli-#{System.unique_integer([:positive])}@example.com"
      new_email = "admin-cli-renamed-#{System.unique_integer([:positive])}@example.com"

      # create-user valid & duplicate error
      out = capture_io(fn -> assert Admin.run(["create-user", email]) == 0 end)
      assert out =~ "#{email} created."

      err = capture_io(:stderr, fn -> assert Admin.run(["create-user", ""]) == 1 end)
      assert err =~ "Could not create"

      # users, login-code, disable, enable, sign-out, clear-password
      users_out = capture_io(fn -> assert Admin.run(["users"]) == 0 end)
      assert users_out =~ email

      code_out = capture_io(fn -> assert Admin.run(["login-code", email]) == 0 end)
      assert code_out =~ "Login code for #{email}:"

      assert capture_io(:stderr, fn -> assert Admin.run(["login-code", "no@example.com"]) == 1 end) =~
               "No user"

      assert capture_io(fn -> assert Admin.run(["disable", email]) == 0 end) =~ "disabled"
      assert capture_io(fn -> assert Admin.run(["enable", email]) == 0 end) =~ "enabled"
      assert capture_io(fn -> assert Admin.run(["sign-out", email]) == 0 end) =~ "signed out"

      assert capture_io(fn -> assert Admin.run(["clear-password", email]) == 0 end) =~
               "Password cleared"

      assert capture_io(:stderr, fn -> assert Admin.run(["sign-out", "no@example.com"]) == 1 end) =~
               "No user"

      assert capture_io(:stderr, fn ->
               assert Admin.run(["clear-password", "no@example.com"]) == 1
             end) =~
               "No user"

      # change-email valid & missing
      assert capture_io(fn -> assert Admin.run(["change-email", email, new_email]) == 0 end) =~
               "changed to #{new_email}"

      assert capture_io(:stderr, fn ->
               assert Admin.run(["change-email", "no@example.com", "x@example.com"]) == 1
             end) =~
               "No user"

      # usage, retention, workspaces, delete-workspace
      assert capture_io(fn -> assert Admin.run(["usage"]) == 0 end) |> is_binary()
      assert capture_io(fn -> assert Admin.run(["retention"]) == 0 end) =~ "Retention applied."
      assert capture_io(fn -> assert Admin.run(["workspaces"]) == 0 end) |> is_binary()
      assert capture_io(fn -> assert Admin.run(["workspaces", new_email]) == 0 end) == ""

      assert capture_io(:stderr, fn -> assert Admin.run(["workspaces", "no@example.com"]) == 1 end) =~
               "No user"

      ws64 = ScenarioFixtures.id64(:crypto.strong_rand_bytes(16))
      assert capture_io(fn -> assert Admin.run(["delete-workspace", ws64]) == 0 end) =~ "purged."

      assert capture_io(:stderr, fn -> assert Admin.run(["delete-workspace", "bad-id"]) == 1 end) =~
               "Invalid workspace id"

      # federation block / blocked / unblock
      srv = "spam-#{System.unique_integer([:positive])}.example"

      assert capture_io(fn ->
               assert Admin.run(["federation", "block", srv, "abuse", "report"]) == 0
             end) =~
               "Blocked federation server"

      assert capture_io(fn -> assert Admin.run(["federation", "blocked"]) == 0 end) =~ srv

      assert capture_io(fn -> assert Admin.run(["federation", "unblock", srv]) == 0 end) =~
               "Unblocked"

      assert capture_io(:stderr, fn -> assert Admin.run(["federation", "unblock", srv]) == 1 end) =~
               "not in the dynamic blocklist"

      # delete-user & unknown command (exit 2)
      assert capture_io(fn -> assert Admin.run(["delete-user", new_email]) == 0 end) =~ "deleted."

      assert capture_io(:stderr, fn -> assert Admin.run(["delete-user", new_email]) == 1 end) =~
               "No user"

      assert capture_io(:stderr, fn -> assert Admin.run(["unknown-cmd"]) == 2 end) =~
               "admin users"
    end
  end

  describe "Refmd.Cluster & Refmd.Cluster.Postgres" do
    test "reports clustering modes and syncs/prunes peers in PostgreSQL" do
      Application.delete_env(:refmd, :cluster_strategy)
      Application.delete_env(:refmd, :dns_cluster_query)
      assert Cluster.mode() == :disabled
      assert Cluster.start() == :ok

      Application.put_env(:refmd, :dns_cluster_query, "refmd.internal")
      assert Cluster.mode() == {:dns, "refmd.internal"}

      Application.put_env(:refmd, :dns_cluster_query, "postgres")
      assert Cluster.mode() == :postgres

      Application.put_env(:refmd, :cluster_strategy, :postgres)
      Application.delete_env(:refmd, :dns_cluster_query)
      assert Cluster.mode() == :postgres

      # Cluster.Postgres sync_once with nonode@nohost is a safe no-op
      assert :ok =
               Cluster.Postgres.sync_once(%{
                 node_name: "nonode@nohost",
                 ttl_ms: 30_000,
                 connect: fn _ -> true end,
                 connected: fn -> [] end
               })

      # Live node heartbeats, prunes stale rows, connects to unseen peers, and skips connected peers
      now = System.system_time(:millisecond)
      self_name = "refmd@10.0.0.1"
      live_peer = "refmd@10.0.0.2"
      already_peer = "refmd@10.0.0.3"
      stale_peer = "refmd@10.0.0.9"

      Repo.insert_all("cluster_nodes", [
        %{name: live_peer, seen_at: now},
        %{name: already_peer, seen_at: now},
        %{name: stale_peer, seen_at: now - 60_000}
      ])

      parent = self()

      state = %{
        node_name: self_name,
        ttl_ms: 30_000,
        connect: fn peer ->
          send(parent, {:connected_to, peer})
          true
        end,
        connected: fn -> [String.to_atom(already_peer)] end
      }

      assert :ok = Cluster.Postgres.sync_once(state)
      assert_receive {:connected_to, :"refmd@10.0.0.2"}
      refute_receive {:connected_to, :"refmd@10.0.0.3"}

      # Stale peer was pruned
      %{rows: stale_rows} =
        Repo.query!("SELECT name FROM cluster_nodes WHERE name = $1", [stale_peer])

      assert stale_rows == []

      # terminate/2 removes own heartbeat row
      assert :ok = Cluster.Postgres.terminate(:normal, state)

      %{rows: self_rows} =
        Repo.query!("SELECT name FROM cluster_nodes WHERE name = $1", [self_name])

      assert self_rows == []
    end
  end

  describe "RefmdWeb.PageController boundaries" do
    test "serves SPA shell on valid routes, 404 on invalid IDs/settings, and 404 when web client disabled",
         %{conn: conn} do
      valid_id = ScenarioFixtures.id64(:crypto.strong_rand_bytes(16))

      assert conn |> get("/") |> html_response(200)
      assert build_conn() |> get("/settings") |> html_response(200)
      assert build_conn() |> get("/settings/account") |> html_response(200)
      assert build_conn() |> get("/settings/INVALID!!") |> response(404)
      assert build_conn() |> get("/#{valid_id}") |> html_response(200)
      assert build_conn() |> get("/#{valid_id}/#{valid_id}") |> html_response(200)
      assert build_conn() |> get("/not-a-valid-id") |> response(404)
      assert build_conn() |> get("/#{valid_id}/bad-doc") |> response(404)

      Application.put_env(:refmd, :web_client_enabled, false)
      assert build_conn() |> get("/") |> response(404)
    end
  end
end
