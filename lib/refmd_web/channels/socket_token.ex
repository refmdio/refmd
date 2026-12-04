defmodule RefmdWeb.SocketToken do
  @moduledoc """
  Short-lived tokens that authenticate a WebSocket connection as a user
  (`docs/sync.md`, section 2). They are issued over HTTPS to an authenticated
  session or access token, and name the user, not the account: the socket
  reads the user's account binding when it connects.
  """

  @salt "socket"
  @max_age 60 * 60

  @doc "Issues a token for a user or a user identifier."
  @spec issue(Refmd.Accounts.User.t() | String.t()) :: String.t()
  def issue(%Refmd.Accounts.User{id: id}), do: issue(id)

  def issue(user_id) when is_binary(user_id),
    do: Phoenix.Token.sign(RefmdWeb.Endpoint, @salt, %{"u" => user_id, "t" => now()})

  @doc "The user identifier a token names, if the token is valid."
  @spec verify(String.t()) :: {:ok, String.t()} | :error
  def verify(token) when is_binary(token) do
    case verify_issued(token) do
      {:ok, user_id, _issued} -> {:ok, user_id}
      :error -> :error
    end
  end

  def verify(_token), do: :error

  @doc """
  The user identifier a token names and when it was issued, in milliseconds
  since the epoch, if the token is valid.
  """
  def verify_issued(token) when is_binary(token) do
    case Phoenix.Token.verify(RefmdWeb.Endpoint, @salt, token, max_age: @max_age) do
      {:ok, %{"u" => user_id, "t" => issued}} when is_binary(user_id) -> {:ok, user_id, issued}
      _ -> :error
    end
  end

  def verify_issued(_token), do: :error

  defp now, do: System.system_time(:millisecond)

  @doc "The token lifetime in seconds."
  def max_age, do: @max_age
end
