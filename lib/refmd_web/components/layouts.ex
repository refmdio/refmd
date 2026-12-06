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
  Renders a server page: its content in a narrow column in the middle of the
  window, with the flash messages above it and, from `footer`, a line under
  it, such as a link to the other of signing in and creating an account.
  `languages`, from `RefmdWeb.Plugs.Locale`, adds a choice of the interface
  language at the bottom of the window, as in the clients.
  """
  attr :flash, :map, required: true
  attr :languages, :list, default: nil
  slot :inner_block, required: true
  slot :footer

  def app(assigns) do
    ~H"""
    <div class="shell">
      <main class="page">
        <.flash kind={:info} flash={@flash} />
        <.flash kind={:error} flash={@flash} />
        {render_slot(@inner_block)}
        <p :for={footer <- @footer} class="aside">{render_slot(footer)}</p>
      </main>
      <footer :if={@languages} class="site-footer">
        <%!-- A menu of the languages, which grow as translations are added;
             it opens without scripts. --%>
        <nav aria-label={gettext("Language")}>
          <details class="language-menu">
            <summary>
              {Enum.find_value(@languages, &(&1.current && &1.label))}
            </summary>
            <ul>
              <li :for={language <- @languages}>
                <a
                  href={language.url}
                  lang={language.lang}
                  aria-current={language.current && "true"}
                >
                  {language.label}
                </a>
              </li>
            </ul>
          </details>
        </nav>
      </footer>
    </div>
    """
  end
end
