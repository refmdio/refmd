defmodule RefmdWeb.ErrorHTML do
  @moduledoc """
  Error pages for HTML requests: complete pages in the interface language,
  with a title, the server's stylesheet, and a way back, and no scripts.
  """

  use RefmdWeb, :html

  # A form submitted from a page whose session has changed, for example after
  # signing out in another tab or a server restart, fails CSRF protection, so
  # the 403 page tells the user what to do.
  def render("403.html", _assigns) do
    page(
      gettext("Page expired"),
      gettext("This page has expired. Go back, reload the page, and try again.")
    )
  end

  def render("404.html", _assigns) do
    page(gettext("Not found"), gettext("This page does not exist."))
  end

  def render(template, _assigns) do
    page(
      Phoenix.Controller.status_message_from_template(template),
      gettext("Something went wrong. Try again in a moment.")
    )
  end

  defp page(title, message) do
    locale = Gettext.get_locale(RefmdWeb.Gettext)
    escape = &(&1 |> Phoenix.HTML.html_escape() |> Phoenix.HTML.safe_to_string())

    Phoenix.HTML.raw("""
    <!doctype html>
    <html lang="#{escape.(locale)}">
    <head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <title>#{escape.(title)} — RefMD</title>
    <link rel="stylesheet" href="/css/pages.css">
    </head>
    <body>
    <header class="site"><a href="/">RefMD</a></header>
    <main class="page"><div class="stack">
    <header><h1>#{escape.(title)}</h1></header>
    <p>#{escape.(message)}</p>
    <p><a href="/login">#{escape.(gettext("Back to sign-in"))}</a></p>
    </div></main>
    </body>
    </html>
    """)
  end
end
