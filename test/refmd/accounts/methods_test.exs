defmodule Refmd.Accounts.MethodsTest do
  use RefmdWeb.ConnCase, async: false

  import Refmd.AccountsFixtures

  alias Refmd.Accounts.Methods

  defp with_env(key, value, fun) do
    previous = Application.get_env(:refmd, key)

    if is_nil(value),
      do: Application.delete_env(:refmd, key),
      else: Application.put_env(:refmd, key, value)

    try do
      fun.()
    after
      if previous,
        do: Application.put_env(:refmd, key, previous),
        else: Application.delete_env(:refmd, key)
    end
  end

  test "enables OpenID Connect only when it is listed and configured" do
    accounts = [login_methods: [:password, :oidc], registration: :open]

    with_env(Refmd.Accounts, accounts, fn ->
      refute Methods.enabled?(:oidc)
      assert build_conn() |> get("/auth/user/oidc") |> response(404)

      with_env(
        :oidc,
        [
          client_id: "c",
          client_secret: "s",
          base_url: "https://idp.example",
          redirect_uri: "https://refmd.example/auth/user/oidc/callback"
        ],
        fn ->
          assert Methods.enabled?(:oidc)
          assert %{client_id: "c"} = Refmd.Accounts.Config.oidc_config()
          assert [%{id: "oidc"}] = Methods.enabled_oidc_providers()

          assert build_conn() |> get("/login") |> html_response(200) =~
                   "Sign in with your organization"

          with_env(
            :oidc_providers,
            %{
              "okta" => %{
                client_id: "ok-c",
                client_secret: "ok-s",
                base_url: "https://okta.example",
                redirect_uri: "https://refmd.example/auth/user/okta/callback",
                name: "Okta SSO"
              },
              "google_ws" => %{
                client_id: "g-c",
                client_secret: "g-s",
                base_url: "https://accounts.google.com",
                redirect_uri: "https://refmd.example/auth/user/google_ws/callback",
                name: "Corp Google"
              }
            },
            fn ->
              login_html = build_conn() |> get("/login") |> html_response(200)
              assert login_html =~ ~s(href="/auth/user/oidc")
              assert login_html =~ ~s(href="/auth/user/okta")
              assert login_html =~ "Sign in with Okta SSO"
              assert login_html =~ ~s(href="/auth/user/google_ws")
              assert login_html =~ "Sign in with Corp Google"
            end
          )
        end
      )
    end)
  end

  test "hides and refuses disabled methods" do
    with_env(Refmd.Accounts, [login_methods: [:email_code], registration: :open], fn ->
      html = build_conn() |> get("/login") |> html_response(200)
      refute html =~ "Create account"
      refute html =~ "passkey"

      conn =
        post(build_conn(), "/login/password", %{
          "email" => "a@example.com",
          "password" => "whatever password"
        })

      assert redirected_to(conn) == "/login"
      assert build_conn() |> post("/login/passkey/options") |> json_response(403)
    end)
  end

  test "operators issue login codes for existing users" do
    user = user_fixture("lost@example.com")
    assert {:error, :no_user} = Refmd.Accounts.LoginCodes.issue_for_operator("nobody@example.com")
    {:ok, code} = Refmd.Accounts.LoginCodes.issue_for_operator("lost@example.com")

    # Operator codes work even when email codes are disabled.
    with_env(Refmd.Accounts, [login_methods: [:password], registration: :open], fn ->
      conn = post(build_conn(), "/login/code", %{"email" => "lost@example.com", "code" => code})
      assert redirected_to(conn) == "/"
      body = conn |> recycle() |> post("/api/socket-token") |> json_response(200)
      assert {:ok, user_id} = RefmdWeb.SocketToken.verify(body["token"])
      assert user_id == user.id
    end)
  end

  @tag :ml_dsa
  test "verifies access tokens signed with ML-DSA-87" do
    if Attesto.MLDSA.supported?("ML-DSA-87") do
      {:ok, jwk} = Attesto.MLDSA.generate_key("ML-DSA-87")
      previous_akp = Application.get_env(:attesto, Attesto.Keystore.StaticAKP)
      previous = Application.get_env(:refmd, AttestoPhoenix.Config)
      Application.put_env(:attesto, Attesto.Keystore.StaticAKP, signing_jwk: jwk)

      Application.put_env(
        :refmd,
        AttestoPhoenix.Config,
        previous
        |> Keyword.put(:access_token_keystore, Attesto.Keystore.StaticAKP)
        |> Keyword.put(:post_quantum_signatures, true)
      )

      try do
        user = user_fixture()

        config =
          :refmd
          |> AttestoPhoenix.Config.from_otp_app()
          |> AttestoPhoenix.Config.to_attesto_config(post_quantum_signatures: true)

        principal = %{
          kind: "user",
          sub: Refmd.OAuth.PrincipalStore.subject(user.id),
          scopes: ["refmd"]
        }

        {:ok, %{access_token: token}} = Attesto.Token.mint(config, principal)
        assert {:ok, claims} = Attesto.Token.verify(config, token)
        assert claims["sub"] == principal.sub
        assert "refmd" in String.split(claims["scope"] || "")

        {:ok, %{access_token: other}} =
          Attesto.Token.mint(config, %{principal | scopes: ["offline_access"]})

        assert {:ok, other_claims} = Attesto.Token.verify(config, other)
        refute "refmd" in String.split(other_claims["scope"] || "")
      after
        Application.put_env(:refmd, AttestoPhoenix.Config, previous)

        if previous_akp,
          do: Application.put_env(:attesto, Attesto.Keystore.StaticAKP, previous_akp),
          else: Application.delete_env(:attesto, Attesto.Keystore.StaticAKP)
      end
    end
  end

  test "detects Google OIDC branding and enables GitHub only when configured" do
    with_env(
      Refmd.Accounts,
      [login_methods: [:password, :oidc, :github], registration: :open],
      fn ->
        with_env(
          :oidc,
          [
            base_url: "https://accounts.google.com",
            client_id: "gid",
            client_secret: "gsec",
            redirect_uri: "https://app.refmd.io/auth/user/oidc/callback"
          ],
          fn ->
            assert %{icon: :google, name: "Google"} = Methods.oidc_provider()
            assert :oidc in Methods.enabled()
            refute :github in Methods.enabled()
          end
        )

        with_env(
          :github,
          [
            client_id: "ghid",
            client_secret: "ghsec",
            redirect_uri: "https://app.refmd.io/auth/user/github/callback"
          ],
          fn ->
            assert :github in Methods.enabled()
          end
        )
      end
    )
  end

  test "protects against removing last enabled method and unlinks valid identities" do
    alias Refmd.Accounts.{Config, UserIdentity}
    alias Refmd.Repo

    user = user_fixture()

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

    with_env(Refmd.Accounts, [login_methods: [:github]], fn ->
      with_env(
        :github,
        [client_id: "c", client_secret: "s", redirect_uri: "http://localhost/cb"],
        fn ->
          with_env(:oidc, nil, fn ->
            with_env(:oidc_providers, nil, fn ->
              assert {:error, :last_method} =
                       Methods.can_remove_method?(user, {:identity, "github"})

              assert {:error, :last_method} = Methods.unlink_provider(user, "github")
            end)
          end)
        end
      )
    end)

    with_env(Refmd.Accounts, [login_methods: [:github, :oidc]], fn ->
      with_env(
        :github,
        [client_id: "c", client_secret: "s", redirect_uri: "http://localhost/cb"],
        fn ->
          with_env(
            :oidc_providers,
            %{
              "corp" => %{
                client_id: "c",
                client_secret: "s",
                base_url: "https://idp.example",
                redirect_uri: "http://localhost/cb"
              }
            },
            fn ->
              assert :ok = Methods.can_remove_method?(user, {:identity, "github"})
              assert :ok = Methods.unlink_provider(user, "github")
              assert {:error, :not_found} = Methods.unlink_provider(user, "github")
              assert {:error, :last_method} = Methods.unlink_provider(user, "oidc:corp")

              assert {:error, :invalid} = Methods.unlink_provider(user, "invalid_provider")
              assert {:error, :invalid} = Methods.unlink_provider(user, "oidc:INVALID!")
              assert {:error, :invalid} = Methods.unlink_provider(user, nil)

              assert is_list(Methods.enabled())
              assert Methods.enabled?(:github)
              assert Config.registration() == Methods.registration()
            end
          )
        end
      )
    end)

    with_env(Refmd.Accounts, [login_methods: [:password, :oidc]], fn ->
      with_env(
        :oidc_providers,
        %{
          "okta" => %{
            "client_id" => "cid-okta",
            "client_secret" => "sec-okta",
            "base_url" => "https://example.okta.com",
            "redirect_uri" => "https://app.refmd.io/auth/user/okta/callback",
            "name" => "Okta SSO"
          },
          "google" => %{
            "client_id" => "cid-g",
            "client_secret" => "sec-g",
            "base_url" => "https://accounts.google.com",
            "redirect_uri" => "https://app.refmd.io/auth/user/google/callback"
          }
        },
        fn ->
          assert Config.enabled?(:oidc)
          assert %{name: "Okta SSO"} = Config.oidc_config("okta")
          assert %{base_url: "https://accounts.google.com"} = Config.oidc_config("google")

          enabled = Config.enabled_oidc_providers()
          assert Enum.any?(enabled, &(&1.id == "okta" and &1.name == "Okta SSO"))
          assert Enum.any?(enabled, &(&1.id == "google" and &1.icon == :google))
        end
      )
    end)
  end
end
