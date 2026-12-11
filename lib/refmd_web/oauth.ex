defmodule RefmdWeb.OAuth do
  @moduledoc """
  The OAuth 2.0 authorization server for native and command-line clients
  (RFC 8252), mounted under `/oauth`. Its access tokens authorize the server's
  HTTPS API on behalf of the signed-in user.
  """

  @doc "The active user named by the request's `Authorization: Bearer` access token."
  @spec user_from_bearer(Plug.Conn.t()) :: {:ok, Refmd.Accounts.User.t()} | :error
  def user_from_bearer(conn) do
    with ["Bearer " <> token] <- Plug.Conn.get_req_header(conn, "authorization") do
      verify_access_token_user(token)
    else
      _ -> :error
    end
  end

  @doc "The user identifier of a valid access token with the `refmd` scope."
  @spec verify_access_token(String.t()) :: {:ok, String.t()} | :error
  def verify_access_token(token) do
    case verify_access_token_user(token) do
      {:ok, %{id: user_id}} -> {:ok, user_id}
      :error -> :error
    end
  end

  defp verify_access_token_user(token) when is_binary(token) do
    # Production access tokens are signed with ML-DSA-87 (RFC 9964), which the
    # verifier accepts only when post-quantum signatures are permitted.
    config =
      :refmd
      |> AttestoPhoenix.Config.from_otp_app()
      |> AttestoPhoenix.Config.to_attesto_config(post_quantum_signatures: true)

    with {:ok, claims} <- Attesto.Token.verify(config, token),
         true <- "refmd" in String.split(claims["scope"] || ""),
         {:ok, user_id} <- Refmd.AuthZ.PrincipalStore.user_id(claims["sub"]),
         {:ok, user} <- Refmd.Accounts.get_active_user(user_id),
         false <- Refmd.Accounts.SignOut.revoked?(user, issued_ms(claims)) do
      {:ok, user}
    else
      _ -> :error
    end
  end

  defp verify_access_token_user(_token), do: :error

  defp issued_ms(%{"iat" => iat}) when is_integer(iat), do: iat * 1000
  defp issued_ms(_claims), do: nil
end
