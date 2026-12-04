defmodule RefmdWeb.AuthZ do
  @moduledoc "Helpers shared by the consent page and the consent policy."

  @doc "The digest of the authorization request at `path`."
  def digest_of(path) do
    query = path |> URI.parse() |> Map.get(:query) || ""
    :crypto.hash(:sha256, query) |> Base.url_encode64(padding: false)
  end
end
