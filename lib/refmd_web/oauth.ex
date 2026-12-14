defmodule RefmdWeb.OAuth do
  @moduledoc """
  The OAuth 2.0 authorization server for native and command-line clients
  (RFC 8252 + PAR RFC 9126 + PKCE S256 RFC 7636 + DPoP RFC 9449 + Issuer
  Identification RFC 9207), mounted under `/oauth`.

  Protected-resource requests (`/api/*`) authenticate through
  `AttestoPhoenix.ProtectedResource`, enforcing DPoP sender-constrained access
  tokens with server-issued nonces and rejecting 256-bit elliptic curves.
  """

  alias AttestoPhoenix.{Config, ProtectedResource}

  @doc """
  DPoP proof algorithms accepted on protected API endpoints.

  Prefers RFC 9964 `ML-DSA-87` wherever the runtime's OpenSSL supports it.
  256-bit curves (`ES256`, `Ed25519`) are never accepted; `ES384` (NIST P-384)
  is permitted only on runtimes lacking OpenSSL 3.5+ ML-DSA support (such as
  development/CI hosts) or during non-prod testing.
  """
  @spec dpop_allowed_algs() :: [String.t()]
  def dpop_allowed_algs do
    if Attesto.MLDSA.supported?("ML-DSA-87") do
      if Application.get_env(:refmd, :allow_es384_dpop, false) do
        ["ML-DSA-87", "ES384"]
      else
        ["ML-DSA-87"]
      end
    else
      ["ES384"]
    end
  end

  @doc """
  Authenticates an API request carrying an OAuth `Authorization: DPoP` token
  and `DPoP` proof through `AttestoPhoenix.ProtectedResource`.

  Returns `{:ok, conn, user}` when the DPoP proof, nonce, token signature,
  `refmd` scope, and active non-revoked user all verify; otherwise returns
  `{:halt, conn}` with the RFC 9449 `401` / `DPoP-Nonce` / `WWW-Authenticate`
  response already sent.
  """
  @spec authenticate_api_conn(Plug.Conn.t()) ::
          {:ok, Plug.Conn.t(), Refmd.Accounts.User.t()} | {:halt, Plug.Conn.t()}
  def authenticate_api_conn(%Plug.Conn{} = conn) do
    config = Config.from_otp_app(:refmd)
    resource_metadata = Config.resource_metadata_url(config, conn, [])

    case ProtectedResource.authenticate(conn, config, resource_metadata,
           core_overrides: [
             dpop_algs: dpop_allowed_algs(),
             allow_http: not config.require_https
           ]
         ) do
      {:ok, conn, claims} ->
        case resolve_user_from_claims(claims) do
          {:ok, user} ->
            {:ok, conn, user}

          :error ->
            {:halt, ProtectedResource.invalid_token(conn, config, resource_metadata, claims)}
        end

      {:halt, conn} ->
        {:halt, conn}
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
      |> Config.from_otp_app()
      |> Config.to_attesto_config(post_quantum_signatures: true)

    with {:ok, claims} <- Attesto.Token.verify(config, token),
         {:ok, user} <- resolve_user_from_claims(claims) do
      {:ok, user}
    else
      _ -> :error
    end
  end

  defp verify_access_token_user(_token), do: :error

  defp resolve_user_from_claims(claims) when is_map(claims) do
    with true <- "refmd" in String.split(claims["scope"] || ""),
         {:ok, user_id} <- Refmd.AuthZ.PrincipalStore.user_id(claims["sub"]),
         {:ok, user} <- Refmd.Accounts.get_active_user(user_id),
         false <- Refmd.Accounts.SignOut.revoked?(user, issued_ms(claims)) do
      {:ok, user}
    else
      _ -> :error
    end
  end

  defp issued_ms(%{"iat" => iat}) when is_integer(iat), do: iat * 1000
  defp issued_ms(_claims), do: nil
end
