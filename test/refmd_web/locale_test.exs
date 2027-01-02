defmodule RefmdWeb.LocaleTest do
  use RefmdWeb.ConnCase, async: false

  import Swoosh.TestAssertions

  test "pages follow the browser's language and the chosen one" do
    japanese =
      build_conn()
      |> put_req_header("accept-language", "xx;q=1.0, ja-JP;q=0.9, en;q=0.5")
      |> get("/login")

    assert html_response(japanese, 200) =~ "RefMD にサインイン"
    assert japanese.resp_body =~ ~r/<html[^>]* lang="ja"/

    english = build_conn() |> get("/login")
    assert html_response(english, 200) =~ "Sign in to RefMD"

    chosen = build_conn() |> put_req_header("accept-language", "ja") |> get("/login?locale=en")
    assert html_response(chosen, 200) =~ "Sign in to RefMD"
    assert %{"refmd_locale" => %{value: "en"}} = chosen.resp_cookies

    # The languages are those with translations; unknown choices are ignored.
    assert RefmdWeb.Plugs.Locale.locales() == ["en", "de", "fr", "ja", "ko", "zh_CN"]
    unknown = build_conn() |> get("/login?locale=xx")
    assert html_response(unknown, 200) =~ "Sign in to RefMD"
    refute Map.has_key?(unknown.resp_cookies, "refmd_locale")
    # Choosing the system's language forgets the choice.
    system =
      build_conn()
      |> put_req_header("accept-language", "ja")
      |> put_req_cookie("refmd_locale", "en")
      |> get("/login?locale=system")

    assert html_response(system, 200) =~ "RefMD にサインイン"
    assert %{"refmd_locale" => %{max_age: 0}} = system.resp_cookies
    assert system.resp_body =~ ~r/href="\/login\?locale=system"[^>]*aria-current="true"/

    regional = build_conn() |> get("/login?locale=ja-JP")
    assert html_response(regional, 200) =~ "RefMD にサインイン"
  end

  test "login code emails are written in the requester's language" do
    email = "locale#{System.unique_integer([:positive])}@example.com"

    build_conn()
    |> put_req_header("accept-language", "ja")
    |> post("/login/code/request", %{"email" => email})

    assert_email_sent(fn sent -> assert sent.subject == "RefMD のログインコード" end)
  end

  test "email login and password reset pages translate Japanese labels and opt out of Cloudflare email obfuscation" do
    email = "ada@example.com"

    password_page =
      build_conn()
      |> put_req_header("accept-language", "ja")
      |> get(~p"/login/password?#{%{email: email}}")
      |> html_response(200)

    assert password_page =~ ~r/<!--email_off-->\s*#{Regex.escape(email)}\s*<!--\/email_off-->/
    assert password_page =~ "パスワードをお忘れですか？"
    refute password_page =~ "Forgot your password?"

    code_page =
      build_conn()
      |> put_req_header("accept-language", "ja")
      |> get(~p"/login/code?#{%{email: email}}")
      |> html_response(200)

    assert code_page =~
             ~r/<!--email_off-->\s*#{Regex.escape(email)} に送りました。15 分間有効です。\s*<!--\/email_off-->/

    reset_page =
      build_conn()
      |> put_req_header("accept-language", "ja")
      |> get(~p"/login/password/reset?#{%{email: email}}")
      |> html_response(200)

    assert reset_page =~ ~r/<!--email_off-->\s*#{Regex.escape(email)}\s*<!--\/email_off-->/
    assert reset_page =~ "パスワードを再設定"
    assert reset_page =~ "確認コード"
    assert reset_page =~ "新しいパスワード"
    assert reset_page =~ "新しいパスワード（確認）"
    refute reset_page =~ "Verification code"
  end
end
