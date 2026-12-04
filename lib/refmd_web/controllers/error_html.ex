defmodule RefmdWeb.ErrorHTML do
  @moduledoc """
  This module is invoked by your endpoint in case of errors on HTML requests.

  See config/config.exs.
  """
  use RefmdWeb, :html

  # If you want to customize your error pages,
  # uncomment the embed_templates/1 call below
  # and add pages to the error directory:
  #
  #   * lib/refmd_web/controllers/error_html/404.html.heex
  #   * lib/refmd_web/controllers/error_html/500.html.heex
  #
  # embed_templates "error_html/*"

  # The default is to render a plain text page based on
  # the template name. For example, "404.html" becomes
  # "Not Found".
  # A form submitted from a page whose session has changed, for example after
  # signing out in another tab or a server restart, fails CSRF protection.
  # The page tells the user what to do instead of only "Forbidden".
  def render("403.html", _assigns) do
    Phoenix.HTML.raw("""
    <!doctype html>
    <html><head><meta charset="utf-8"><title>RefMD</title></head>
    <body style="font: 16px/1.5 system-ui, sans-serif; max-width: 32rem; margin: 4rem auto; padding: 0 1rem">
    <p>#{gettext("This page has expired. Go back, reload the page, and try again.")}</p>
    <p><a href="/login">#{gettext("Back to sign-in")}</a></p>
    </body></html>
    """)
  end

  def render(template, _assigns) do
    Phoenix.Controller.status_message_from_template(template)
  end
end
