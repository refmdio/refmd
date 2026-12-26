defmodule RefmdWeb.LoginControllerTest do
  use RefmdWeb.ConnCase, async: false

  import Swoosh.TestAssertions
  import Refmd.AccountsFixtures

  alias Refmd.Accounts.LoginCodes

  setup do
    :ets.delete_all_objects(Refmd.RateLimit)
    :ok
  end

  defp sign_in_session(conn) do
    conn |> post(~p"/api/socket-token") |> json_response(200)
  end

  test "signing in asks for the address first, then for a password or a code", %{conn: conn} do
    html = conn |> get(~p"/login") |> html_response(200)
    assert html =~ "Sign in to RefMD"
    assert html =~ ~s(action="/login/continue")
    assert html =~ ~s(href="/register")
    refute html =~ ~s(type="password")
    refute html =~ "Sign in with your organization"

    # The next step does not tell whether the address has an account.
    for email <- ["nobody@example.com", "ada@example.com"] do
      conn = post(build_conn(), ~p"/login/continue", %{"email" => email})
      assert redirected_to(conn) == "/login/password?" <> URI.encode_query(%{email: email})
    end

    page =
      build_conn()
      |> get(~p"/login/password?#{%{email: "ada@example.com"}}")
      |> html_response(200)

    # The address goes with the password for password managers, and a code
    # is the way for those who forgot the password.
    assert page =~
             ~r/<input[^>]*name="email"[^>]*value="ada@example.com"[^>]*autocomplete="username"/s

    assert page =~ ~s(autocomplete="current-password")
    assert page =~ ~s(formaction="/login/code/request")
    assert page =~ ~s(href="/login?email=ada%40example.com")

    # Without an address, the steps start over.
    assert build_conn() |> get(~p"/login/password") |> redirected_to() == "/login"
    assert build_conn() |> get(~p"/login/code") |> redirected_to() == "/login"
  end

  test "creating an account is a page of its own", %{conn: conn} do
    page = conn |> get(~p"/register?#{%{email: "new@example.com"}}") |> html_response(200)
    assert page =~ ~r/<title[^>]*>Create account — RefMD<\/title>/
    assert page =~ ~s(action="/register")
    assert page =~ ~s(value="new@example.com")
    assert page =~ ~s(autocomplete="new-password")
    assert page =~ ~s(aria-describedby="register-password-hint")
    assert page =~ ~s(href="/login")
    refute page =~ "/login/continue"
  end

  test "server pages run no scripts and send passkey users to the web client", %{conn: conn} do
    conn = get(conn, ~p"/login")
    [policy] = get_resp_header(conn, "content-security-policy")
    assert policy =~ "script-src 'none'"
    assert policy =~ "font-src 'self'"
    assert policy =~ "frame-ancestors 'none'"
    page = html_response(conn, 200)
    refute page =~ "<script"
    assert page =~ ~s(href="/?passkey=1")
    assert page =~ ~r/<title[^>]*>Sign in — RefMD<\/title>/

    for path <- [
          ~p"/login",
          ~p"/login/password?#{%{email: "a@example.com"}}",
          ~p"/login/code?#{%{email: "a@example.com"}}",
          ~p"/register"
        ] do
      page = build_conn() |> get(path) |> html_response(200)
      assert length(Regex.scan(~r/<h1>/, page)) == 1, path

      # Every visible field has its own id, which its label names.
      ids = Regex.scan(~r/<input[^>]* id="([^"]+)"/, page, capture: :all_but_first)
      assert ids == Enum.uniq(ids), path

      for [id] <- ids do
        assert page =~ ~s(for="#{id}"), "#{path} #{id}"
      end

      # The language can be chosen on every step, keeping its address.
      assert page =~ "locale=system", path
      assert page =~ "locale=ja", path
    end
  end

  defp sent_code do
    assert_email_sent(fn email ->
      [code] = Regex.run(~r/\b\d{8}\b/, email.text_body)
      send(self(), {:code, code})
      true
    end)

    assert_received {:code, code}
    code
  end

  test "registers with a password after confirming the address, signs out, and signs in again",
       %{conn: conn} do
    params = %{
      "email" => "ada@example.com",
      "password" => "correct horse battery",
      "password_confirmation" => "correct horse battery"
    }

    conn = post(conn, ~p"/register", params)
    assert redirected_to(conn) =~ "/login/code"
    code = sent_code()

    # The password does not sign in before the address is confirmed.
    unconfirmed =
      post(build_conn(), ~p"/login/password", %{
        "email" => "ada@example.com",
        "password" => "correct horse battery"
      })

    assert redirected_to(unconfirmed) =~ "/login/password?"

    conn =
      post(conn |> recycle(), ~p"/login/code", %{"email" => "ada@example.com", "code" => code})

    assert redirected_to(conn) == "/"
    assert %{"token" => _, "account" => nil} = sign_in_session(conn)

    conn = conn |> recycle() |> post(~p"/logout")
    assert redirected_to(conn) == "/login"
    assert conn |> recycle() |> post(~p"/api/socket-token") |> json_response(401)

    conn =
      build_conn()
      |> post(~p"/login/password", %{"email" => "ada@example.com", "password" => "wrong password"})

    assert redirected_to(conn) == "/login/password?email=ada%40example.com"

    conn =
      build_conn()
      |> get("/login?" <> URI.encode_query(%{return_to: "/oauth/authorize?client_id=x"}))
      |> recycle()
      |> post(~p"/login/password", %{
        "email" => "ada@example.com",
        "password" => "correct horse battery"
      })

    assert redirected_to(conn) == "/oauth/authorize?client_id=x"

    # Paths that a browser would turn into another origin are not kept, so
    # no sign-in ends there. (Checked on the session, without further sign-in
    # attempts, which the rate limit counts.)
    for unsafe <- [
          "/\t/evil.example",
          "/\n/evil.example",
          "/%09/evil.example",
          "//evil.example",
          "/\\evil.example"
        ] do
      conn = build_conn() |> get("/login?" <> URI.encode_query(%{return_to: unsafe}))
      assert Plug.Conn.get_session(conn, :return_to) == nil, inspect(unsafe)
    end

    kept =
      build_conn() |> get("/login?" <> URI.encode_query(%{return_to: "/oauth/authorize?x=1"}))

    assert Plug.Conn.get_session(kept, :return_to) == "/oauth/authorize?x=1"
  end

  test "a password set by someone who never confirmed the address is discarded" do
    params = %{
      "email" => "owner@example.com",
      "password" => "squatter password",
      "password_confirmation" => "squatter password"
    }

    post(build_conn(), ~p"/register", params)
    _squatter_code = sent_code()

    # The owner of the address signs in with an email code.
    post(build_conn(), ~p"/login/code/request", %{"email" => "owner@example.com"})
    code = sent_code()
    conn = post(build_conn(), ~p"/login/code", %{"email" => "owner@example.com", "code" => code})
    assert redirected_to(conn) == "/"

    squatter =
      post(build_conn(), ~p"/login/password", %{
        "email" => "owner@example.com",
        "password" => "squatter password"
      })

    assert redirected_to(squatter) =~ "/login/password?"
  end

  test "a failed registration never carries the password back", %{conn: conn} do
    password = "a password nobody else knows"

    conn =
      post(conn, ~p"/register", %{
        "email" => "echo@example.com",
        "password" => password,
        "password_confirmation" => password <> " but different"
      })

    message = Phoenix.Flash.get(conn.assigns.flash, :error)
    assert message =~ "do not match"
    refute message =~ password

    # The session cookie that carries the flash is encrypted.
    %{value: cookie} = conn.resp_cookies["_refmd_key"]
    refute cookie =~ "match"

    for part <- String.split(cookie, "."),
        {:ok, decoded} <- [Base.url_decode64(part, padding: false)] do
      refute decoded =~ "do not match"
      refute decoded =~ password
    end
  end

  test "refuses passwords that are too short", %{conn: conn} do
    conn =
      post(conn, ~p"/register", %{
        "email" => "short@example.com",
        "password" => "short",
        "password_confirmation" => "short"
      })

    assert redirected_to(conn) == "/register?email=short%40example.com"
    message = Phoenix.Flash.get(conn.assigns.flash, :error)
    assert message =~ "at least 12 characters"
    refute message =~ "short"
  end

  test "signs in with a code sent by email", %{conn: conn} do
    conn = post(conn, ~p"/login/code/request", %{"email" => "code@example.com"})
    assert redirected_to(conn) =~ "/login/code"

    assert_email_sent(fn email ->
      [code] = Regex.run(~r/\b\d{8}\b/, email.text_body)
      send(self(), {:code, code})
      true
    end)

    assert_received {:code, code}

    wrong =
      post(build_conn(), ~p"/login/code", %{"email" => "code@example.com", "code" => "00000000"})

    assert redirected_to(wrong) =~ "/login/code"

    conn = post(build_conn(), ~p"/login/code", %{"email" => "code@example.com", "code" => code})
    assert redirected_to(conn) == "/"
    assert %{"token" => _} = sign_in_session(conn)

    # A code is used once.
    again = post(build_conn(), ~p"/login/code", %{"email" => "code@example.com", "code" => code})
    assert redirected_to(again) =~ "/login/code"
  end

  test "limits attempts on a code" do
    {:ok, code} = LoginCodes.issue("tries@example.com", :email)

    for _ <- 1..5 do
      assert :error = LoginCodes.verify("tries@example.com", "12345678")
    end

    assert :error = LoginCodes.verify("tries@example.com", code)
  end

  test "operator codes sign in existing users only" do
    user = user_fixture("operator@example.com")
    {:ok, code} = LoginCodes.issue("operator@example.com", :operator)
    assert {:ok, signed_in} = LoginCodes.verify("operator@example.com", code)
    assert signed_in.id == user.id

    {:ok, code} = LoginCodes.issue("nobody@example.com", :operator)
    assert :error = LoginCodes.verify("nobody@example.com", code)
  end

  describe "with invite-only registration" do
    setup do
      previous = Application.get_env(:refmd, Refmd.Accounts)

      Application.put_env(
        :refmd,
        Refmd.Accounts,
        Keyword.put(previous, :registration, :invite_only)
      )

      on_exit(fn -> Application.put_env(:refmd, Refmd.Accounts, previous) end)
    end

    test "admits only invited addresses", %{conn: conn} do
      params = %{
        "password" => "correct horse battery",
        "password_confirmation" => "correct horse battery"
      }

      conn = post(conn, ~p"/register", Map.put(params, "email", "stranger@example.com"))
      assert redirected_to(conn) =~ "/register?"
      assert Phoenix.Flash.get(conn.assigns.flash, :error) =~ "invitation"

      {:ok, _} =
        Refmd.Accounts.Invitations.invite(
          "guest@example.com",
          :crypto.strong_rand_bytes(16),
          :crypto.strong_rand_bytes(16),
          <<1>>
        )

      conn = post(build_conn(), ~p"/register", Map.put(params, "email", "guest@example.com"))
      assert redirected_to(conn) =~ "/login/code"
    end
  end

  test "validates password reset forms, email_code-only continue, and logout", %{conn: conn} do
    assert conn |> post("/login/continue", %{}) |> redirected_to() == "/login"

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

    previous = Application.get_env(:refmd, Refmd.Accounts)
    on_exit(fn -> Application.put_env(:refmd, Refmd.Accounts, previous) end)
    Application.put_env(:refmd, Refmd.Accounts, login_methods: [:email_code])

    assert build_conn()
           |> post("/login/continue", %{"email" => "someone@example.com"})
           |> redirected_to() =~ "/login/code"

    assert build_conn() |> get("/login/code") |> redirected_to() == "/login"
    assert build_conn() |> post("/logout") |> redirected_to() == "/login"
  end
end
