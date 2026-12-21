defmodule RefmdWeb.ErrorJSON do
  @moduledoc """
  Renders JSON error responses from HTTP status templates.
  """

  def render(template, _assigns) do
    %{errors: %{detail: Phoenix.Controller.status_message_from_template(template)}}
  end
end
