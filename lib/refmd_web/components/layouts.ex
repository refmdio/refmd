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

  @doc """
  Renders a server page with its flash messages. `locale` adds links to the
  page in each interface language at the trailing end of the header.
  """
  attr :flash, :map, required: true
  attr :locale, :string, default: nil
  slot :inner_block, required: true

  def app(assigns) do
    ~H"""
    <header class="site">
      <a href="/">RefMD</a>
      <nav :if={@locale} aria-label={gettext("Language")} class="languages">
        <a href="?locale=en" lang="en" aria-current={@locale == "en" && "true"}>English</a>
        <a href="?locale=ja" lang="ja" aria-current={@locale == "ja" && "true"}>日本語</a>
      </nav>
    </header>
    <.flash kind={:info} flash={@flash} />
    <.flash kind={:error} flash={@flash} />
    <main class="page">
      {render_slot(@inner_block)}
    </main>
    """
  end
end
