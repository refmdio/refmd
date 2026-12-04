defmodule Mix.Tasks.Refmd.Gen.OauthKey do
  @shortdoc "Generates the ML-DSA-87 key that signs OAuth access tokens"

  @moduledoc """
  Prints a new ML-DSA-87 private key as an RFC 9964 AKP JWK, the value of the
  `REFMD_OAUTH_SIGNING_JWK` environment variable of a production server:

      mix refmd.gen.oauth_key

  ML-DSA needs Erlang/OTP 29 or later built with OpenSSL 3.5 or later.
  """

  use Mix.Task

  @impl true
  def run(_args) do
    case Attesto.MLDSA.generate_key("ML-DSA-87") do
      {:ok, jwk} -> Mix.shell().info(JSON.encode!(jwk))
      {:error, reason} -> Mix.raise("ML-DSA-87 is not available: #{inspect(reason)}")
    end
  end
end
