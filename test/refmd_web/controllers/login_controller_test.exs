defmodule RefmdWeb.LoginControllerTest do
  use RefmdWeb.ConnCase, async: false

  import Swoosh.TestAssertions
  import Refmd.AccountsFixtures

  alias Refmd.Accounts.LoginCodes

  defp sign_in_session(conn) do
    conn |> post(~p"/api/socket-token") |> json_response(200)
  end

  test "shows the enabled login methods", %{conn: conn} do
    html = conn |> get(~p"/login") |> html_response(200)
    assert html =~ "Sign in to RefMD"
    assert html =~ "Email me a code"
    refute html =~ "Sign in with your organization"
  end

  test "server pages run no scripts and send passkey users to the web client", %{conn: conn} do
    conn = get(conn, ~p"/login")
    [policy] = get_resp_header(conn, "content-security-policy")
    assert policy =~ "script-src 'none'"
    assert policy =~ "frame-ancestors 'none'"
    page = html_response(conn, 200)
    refute page =~ "<script"
    assert page =~ ~s(href="/?passkey=1")
    assert page =~ ~r/<title[^>]*>Sign in — RefMD<\/title>/
    assert length(Regex.scan(~r/<h1>/, page)) == 1

    # Every field has its own id, which its label names.
    ids = Regex.scan(~r/<input[^>]* id="([^"]+)"/, page, capture: :all_but_first)
    assert ids == Enum.uniq(ids)

    for [id] <- ids do
      assert page =~ ~s(for="#{id}"), id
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

    assert redirected_to(unconfirmed) == "/login"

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

    assert redirected_to(conn) == "/login"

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

    assert redirected_to(squatter) == "/login"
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

    assert redirected_to(conn) == "/login"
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
      assert redirected_to(conn) == "/login"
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
end
