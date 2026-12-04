defmodule RefmdWeb.SocketToken do
  @moduledoc """
  Short-lived tokens that authenticate a WebSocket connection as an account.
  They are issued over HTTPS to an authenticated session or access token.
  """

  @salt "socket"
  @max_age 60 * 60

  @doc "Issues a token for the account with identifier `account`."
  @spec issue(binary()) :: String.t()
  def issue(<<_::128>> = account) do
    Phoenix.Token.sign(RefmdWeb.Endpoint, @salt, Base.url_encode64(account, padding: false))
  end

  @doc "The account a token names, if the token is valid."
  @spec verify(String.t()) :: {:ok, binary()} | :error
  def verify(token) do
    with {:ok, encoded} <-
           Phoenix.Token.verify(RefmdWeb.Endpoint, @salt, token, max_age: @max_age),
         {:ok, <<_::128>> = account} <- Base.url_decode64(encoded, padding: false) do
      {:ok, account}
    else
      _ -> :error
    end
  end
end
