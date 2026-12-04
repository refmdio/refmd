defmodule RefmdWeb.GuestToken do
  @moduledoc """
  Tokens that authenticate a guest's WebSocket connection, issued at guest
  registration (`docs/sync.md`, section 9.1).
  """

  @salt "guest socket"
  @max_age 7 * 24 * 60 * 60

  @doc "Issues a token for a registered guest."
  def issue(workspace, link, certificate) do
    Phoenix.Token.sign(RefmdWeb.Endpoint, @salt, %{
      "w" => workspace,
      "l" => link,
      "c" => certificate
    })
  end

  # A guest renews its registration with an expired token up to this age.
  @renewal_max_age 365 * 24 * 60 * 60

  @doc """
  The guest an earlier token names, for renewing a registration: the token
  may have expired, but not more than a year ago.
  """
  def verify_for_renewal(token) when is_binary(token) do
    case Phoenix.Token.verify(RefmdWeb.Endpoint, @salt, token, max_age: @renewal_max_age) do
      {:ok, %{"w" => workspace, "l" => link, "c" => certificate}} ->
        {:ok, {workspace, link, certificate}}

      _ ->
        :error
    end
  end

  def verify_for_renewal(_token), do: :error

  @doc "The guest a token names, if the token is valid."
  def verify(token) do
    case Phoenix.Token.verify(RefmdWeb.Endpoint, @salt, token, max_age: @max_age) do
      {:ok, %{"w" => workspace, "l" => link, "c" => certificate}} ->
        {:ok, {workspace, link, certificate}}

      _ ->
        :error
    end
  end
end
