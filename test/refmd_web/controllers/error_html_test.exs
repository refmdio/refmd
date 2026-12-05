defmodule RefmdWeb.ErrorHTMLTest do
  use RefmdWeb.ConnCase, async: true

  import Phoenix.Template, only: [render_to_string: 4]

  test "error pages are complete pages with a language, a title, and a way back" do
    for status <- ["404", "500"] do
      page = render_to_string(RefmdWeb.ErrorHTML, status, "html", [])
      assert page =~ ~r/<html lang="[a-z]+">/
      assert page =~ ~r/<title>[^<]+ — RefMD<\/title>/
      assert page =~ ~s(href="/login")
      refute page =~ "<script"
    end

    assert render_to_string(RefmdWeb.ErrorHTML, "500", "html", []) =~
             "<title>Internal Server Error — RefMD</title>"
  end

  test "an expired form explains what to do" do
    page = render_to_string(RefmdWeb.ErrorHTML, "403", "html", [])
    assert page =~ "expired"
    assert page =~ ~s(href="/login")
  end
end
