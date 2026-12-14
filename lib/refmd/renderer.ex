defmodule Refmd.Renderer do
  @moduledoc """
  Plaintext publication Markdown rendering and SVG-to-PNG rasterization NIF
  (`native/refmd_renderer`).

  Kept separate from `Refmd.Protocol` so zero-knowledge cryptographic protocol
  verification has no HTML, Markdown, SVG, or font-rendering dependencies.
  """

  use Rustler, otp_app: :refmd, crate: "refmd_renderer"

  @doc """
  Renders published Markdown to `{html, description, toc_entries}`, where each
  TOC entry is `{level, id, text}`.
  """
  @spec render_publication(String.t()) ::
          {String.t(), String.t() | nil, [{pos_integer(), String.t(), String.t()}]}
  def render_publication(_markdown), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  Renders an SVG string to PNG bytes using bundled fonts in `fonts_dir` and
  system fallback fonts.
  """
  @spec render_svg_to_png(String.t(), String.t()) :: {:ok, binary()} | {:error, String.t()}
  def render_svg_to_png(_svg, _fonts_dir), do: :erlang.nif_error(:nif_not_loaded)
end
