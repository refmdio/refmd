defmodule RefmdWeb.ErrorHTMLTest do
  use RefmdWeb.ConnCase, async: true

  # Bring render_to_string/4 for testing custom views
  import Phoenix.Template, only: [render_to_string: 4]

  test "renders 404.html" do
    assert render_to_string(RefmdWeb.ErrorHTML, "404", "html", []) == "Not Found"
  end

  test "renders 500.html" do
    assert render_to_string(RefmdWeb.ErrorHTML, "500", "html", []) == "Internal Server Error"
  end

  test "an expired form explains what to do" do
    page = render_to_string(RefmdWeb.ErrorHTML, "403", "html", [])
    assert page =~ "expired"
    assert page =~ ~s(href="/login")
  end
end
