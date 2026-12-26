defmodule Refmd.NifBoundariesTest do
  use ExUnit.Case, async: true
  use ExUnitProperties

  alias Refmd.{Protocol, Renderer}

  @png_magic <<137, 80, 78, 71, 13, 10, 26, 10>>

  describe "Refmd.Renderer.render_publication/1 boundaries" do
    test "handles empty, GFM, headings/TOC, CJK/Unicode, and sanitizes XSS" do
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

  describe "Refmd.Renderer.render_svg_to_png/2 boundaries" do
    test "rasterizes valid SVG to PNG and returns clean errors on malformed/degenerate SVGs" do
      fonts_dir = Application.app_dir(:refmd, "priv/static/fonts")

      valid_svg = """
      <svg xmlns="http://www.w3.org/2000/svg" width="120" height="63">
        <rect width="120" height="63" fill="#111111"/>
      </svg>
      """

      assert {:ok, <<@png_magic, _rest::binary>>} =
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

      # Oversized SVG dimensions are safely clamped (never OOMs or crashes BEAM)
      oversized =
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100000\" height=\"100000\"></svg>"

      case Renderer.render_svg_to_png(oversized, fonts_dir) do
        {:ok, <<@png_magic, _len::32, "IHDR", w::32, h::32, _::binary>>} ->
          assert w <= 2400 and h <= 2400

        {:error, msg} ->
          assert is_binary(msg)
      end
    end
  end

  describe "Refmd.Protocol NIF corruption & truncation resilience" do
    property "never crashes BEAM on arbitrary corrupted/truncated binary inputs" do
      ws_id = <<1::128>>
      acct_view = Protocol.account_view_new(ws_id)

      check all(bin <- binary(max_length: 256)) do
        assert match?({:error, _}, Protocol.account_view_apply(acct_view, bin)) or
                 match?({:ok, _}, Protocol.account_view_apply(acct_view, bin))

        assert match?({:error, _}, Protocol.federated_workspace_view_create(bin, []))

        assert match?(
                 {:error, _},
                 Protocol.server_key_document_verify(bin, "a.test", 1_700_000_000_000, nil)
               )

        assert match?({:error, _}, Protocol.attachment_manifest_check(bin, []))
        assert match?({:error, _}, Protocol.attachment_manifest_v2_check(bin, []))
        assert match?({:error, _}, Protocol.authorization_entry_v1_info(bin))
        assert match?({:error, _}, Protocol.authorization_entry_v2_info(bin))

        assert match?(
                 {:error, _},
                 Protocol.federated_invite_verify(bin, acct_view, 1_700_000_000_000)
               )
      end
    end
  end
end
