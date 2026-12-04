defmodule RefmdWeb.AccessTokens do
  @moduledoc """
  Resolves the user of an `Authorization: Bearer` access token issued by the
  server's OAuth 2.0 authorization server to native and command-line clients.
  """

  @doc "The user named by the request's access token."
  @spec user_from_bearer(Plug.Conn.t()) :: {:ok, Refmd.Accounts.User.t()} | :error
  def user_from_bearer(conn) do
    with ["Bearer " <> token] <- Plug.Conn.get_req_header(conn, "authorization"),
         {:ok, user_id} <- RefmdWeb.OAuth.verify_access_token(token),
         {:ok, user} <- Refmd.Accounts.get_active_user(user_id) do
      {:ok, user}
    else
      _ -> :error
    end
  end
end
