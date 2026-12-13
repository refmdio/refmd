defmodule RefmdWeb.PublicationTheme do
  @moduledoc """
  Shared default light and dark color palettes for published document HTML pages
  and their Open Graph preview cards.
  """

  @default_light %{
    "bg" => "#ffffff",
    "fg" => "#1f2328",
    "muted" => "#59636e",
    "accent" => "#0969da",
    "border" => "#d0d7de",
    "surface" => "#f6f8fa",
    "code_bg" => "#f6f8fa",
    "code_fg" => "#1f2328",
    "quote_border" => "#0969da"
  }

  @default_dark %{
    "bg" => "#0d1117",
    "fg" => "#e6edf3",
    "muted" => "#8b949e",
    "accent" => "#58a6ff",
    "border" => "#30363d",
    "surface" => "#161b22",
    "code_bg" => "#161b22",
    "code_fg" => "#e6edf3",
    "quote_border" => "#58a6ff"
  }

  @doc "Default light palette for published documents."
  def default_light, do: @default_light

  @doc "Default dark palette for published documents."
  def default_dark, do: @default_dark
end
