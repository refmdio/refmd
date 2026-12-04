defmodule RefmdWeb.LocaleTest do
  use RefmdWeb.ConnCase, async: false

  import Swoosh.TestAssertions

  test "pages follow the browser's language and the chosen one" do
    japanese =
      build_conn()
      |> put_req_header("accept-language", "fr;q=1.0, ja-JP;q=0.9, en;q=0.5")
      |> get("/login")

    assert html_response(japanese, 200) =~ "RefMD にサインイン"
    assert japanese.resp_body =~ ~r/<html[^>]* lang="ja"/

    english = build_conn() |> get("/login")
    assert html_response(english, 200) =~ "Sign in to RefMD"

    chosen = build_conn() |> put_req_header("accept-language", "ja") |> get("/login?locale=en")
    assert html_response(chosen, 200) =~ "Sign in to RefMD"
    assert %{"refmd_locale" => %{value: "en"}} = chosen.resp_cookies
  end

  test "login code emails are written in the requester's language" do
    email = "locale#{System.unique_integer([:positive])}@example.com"

    build_conn()
    |> put_req_header("accept-language", "ja")
    |> post("/login/code/request", %{"email" => email})

    assert_email_sent(fn sent -> assert sent.subject == "RefMD のログインコード" end)
  end
end
