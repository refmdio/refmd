defmodule RefmdWeb.ConsentHTML do
  @moduledoc "The OAuth consent page."

  use RefmdWeb, :html

  embed_templates "consent_html/*"
end
