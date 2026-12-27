defmodule Refmd.RendererTest do
  use ExUnit.Case, async: true

  alias Refmd.Renderer

  @png_magic <<137, 80, 78, 71, 13, 10, 26, 10>>

  describe "render_publication/1" do
    test "renders empty input, GFM tables/tasks/code, CJK headings/TOC, and strips XSS payloads" do
      {empty_html, empty_desc, empty_toc} = Renderer.render_publication("")
      assert empty_html == ""
      assert empty_desc == nil
      assert empty_toc == []

      markdown = """
      # 日本語タイトル 🚀

      A short summary paragraph with **bold** and `code`.

      ## Section Two

      | Col A | Col B |
      | ----- | ----- |
      | 1     | 2     |

      - [x] Done
      - [ ] Pending

      ```elixir
      IO.puts(:ok)
      ```

      <script>alert("xss")</script>
      <img src="x" onerror="alert(1)">
      [click](javascript:alert(1))
      """

      {html, desc, toc} = Renderer.render_publication(markdown)
      assert html =~ "日本語タイトル 🚀"
      assert html =~ "<table>"
      assert html =~ "<code"
      refute html =~ "<script>"
      refute html =~ "onerror="
      refute html =~ "javascript:"

      assert is_binary(desc) and desc =~ "A short summary paragraph"
      assert [{1, _, "日本語タイトル 🚀"}, {2, _, "Section Two"}] = toc
    end
  end

  describe "render_svg_to_png/2" do
    test "rasterizes valid SVG, rejects malformed or zero-area SVGs, and clamps oversized dimensions to 2400x2400" do
      fonts_dir = Application.app_dir(:refmd, "priv/static/fonts")

      valid_svg = """
      <svg xmlns="http://www.w3.org/2000/svg" width="120" height="63">
        <rect width="120" height="63" fill="#111111"/>
      </svg>
      """

      assert {:ok, <<@png_magic, _len::32, "IHDR", 120::32, 63::32, _rest::binary>>} =
               Renderer.render_svg_to_png(valid_svg, fonts_dir)

      for bad_svg <- [
            "",
            "<not-xml",
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"0\" height=\"0\"></svg>",
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"-10\" height=\"10\"></svg>"
          ] do
        assert {:error, msg} = Renderer.render_svg_to_png(bad_svg, fonts_dir)
        assert is_binary(msg)
      end

      oversized =
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100000\" height=\"100000\"></svg>"

      assert {:ok, <<@png_magic, _len::32, "IHDR", 2400::32, 2400::32, _::binary>>} =
               Renderer.render_svg_to_png(oversized, fonts_dir)
    end
  end
end
