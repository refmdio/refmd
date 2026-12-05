defmodule RefmdWeb.Layouts do
  @moduledoc """
  This module holds layouts and related functionality
  used by your application.
  """
  use RefmdWeb, :html

  # Embed all files in layouts/* within this module.
  # The default root.html.heex file contains the HTML
  # skeleton of your application, namely HTML headers
  # and other static content.
  embed_templates "layouts/*"

  @doc "Renders a server page with its flash messages."
  attr :flash, :map, required: true
  slot :inner_block, required: true

  def app(assigns) do
    ~H"""
    <header class="site"><a href="/">RefMD</a></header>
    <.flash kind={:info} flash={@flash} />
    <.flash kind={:error} flash={@flash} />
    <main class="page">
      {render_slot(@inner_block)}
    </main>
    """
  end
end
