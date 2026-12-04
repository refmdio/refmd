defmodule RefmdWeb.PageControllerTest do
  use RefmdWeb.ConnCase

  test "GET /", %{conn: conn} do
    conn = get(conn, ~p"/")
    response = html_response(conn, 200)

    assert response =~ ~s(data-rust-ui="gpui")
  end

  test "share links open the web client", %{conn: conn} do
    page = conn |> get("/s/AAAAAAAAAAAAAAAAAAAAAA/AQEBAQEBAQEBAQEBAQEBAQ") |> html_response(200)
    assert page =~ ~s(data-rust-ui="gpui")
  end
end
