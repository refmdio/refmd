defmodule Refmd.Accounts.Secrets do
  @moduledoc """
  Supplies the token signing secret and the OpenID Connect settings from the
  application environment, so that none of them is compiled into the release.
  """

  use AshAuthentication.Secret

  @impl true
  def secret_for([:authentication, :tokens, :signing_secret], _resource, _opts, _context) do
    Application.fetch_env(:refmd, :token_signing_secret)
  end

  def secret_for([:authentication, :strategies, :oidc, key], _resource, _opts, _context) do
    case Refmd.Accounts.Methods.oidc_config() do
      %{^key => value} when is_binary(value) -> {:ok, value}
      _ -> :error
    end
  end

  def secret_for([:authentication, :strategies, :github, key], _resource, _opts, _context) do
    case Refmd.Accounts.Methods.github_config() do
      %{^key => value} when is_binary(value) -> {:ok, value}
      _ -> :error
    end
  end

  def secret_for(_path, _resource, _opts, _context), do: :error
end
