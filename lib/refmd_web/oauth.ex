defmodule RefmdWeb.OAuth do
  @moduledoc """
  The OAuth 2.0 authorization server for native and command-line clients
  (RFC 8252), mounted under `/oauth`. Its access tokens authorize the server's
  HTTPS API on behalf of the signed-in user.
  """

  @doc "The user identifier of a valid access token with the `refmd` scope."
  @spec verify_access_token(String.t()) :: {:ok, String.t()} | :error
  def verify_access_token(token) when is_binary(token) do
    # Production access tokens are signed with ML-DSA-87 (RFC 9964), which the
    # verifier accepts only when post-quantum signatures are permitted.
    config =
      :refmd
      |> AttestoPhoenix.Config.from_otp_app()
      |> AttestoPhoenix.Config.to_attesto_config(post_quantum_signatures: true)

    with {:ok, claims} <- Attesto.Token.verify(config, token),
         true <- "refmd" in String.split(claims["scope"] || ""),
         {:ok, user_id} <- Refmd.AuthZ.PrincipalStore.user_id(claims["sub"]),
         {:ok, user} <- Refmd.Accounts.get_user(user_id, authorize?: false),
         false <- Refmd.Accounts.SignOut.revoked?(user, issued_ms(claims)) do
      {:ok, user_id}
    else
      _ -> :error
    end
  end

  def verify_access_token(_token), do: :error

  defp issued_ms(%{"iat" => iat}) when is_integer(iat), do: iat * 1000
  defp issued_ms(_claims), do: nil
end
