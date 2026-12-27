defmodule RefmdWeb.ConsentControllerTest do
  use RefmdWeb.ConnCase, async: true

  alias Refmd.AccountsFixtures

  test "returns 400 on missing or invalid consent decision params" do
    user = AccountsFixtures.user_fixture()

    conn =
      build_conn()
      |> Phoenix.ConnTest.init_test_session(%{})
      |> RefmdWeb.Session.sign_in(user)

    assert conn |> post("/oauth/consent", %{}) |> response(400)

    assert build_conn()
           |> Phoenix.ConnTest.init_test_session(%{})
           |> RefmdWeb.Session.sign_in(user)
           |> post("/oauth/consent", %{"state" => "missing", "decision" => "approve"})
           |> response(400)
  end
end
