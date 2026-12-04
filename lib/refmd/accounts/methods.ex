defmodule Refmd.Accounts.Methods do
  @moduledoc """
  The login methods and registration policy that the operator configures
  (requirements F-ACCT-1 and F-ACCT-3):

      config :refmd, Refmd.Accounts,
        login_methods: [:password, :email_code, :oidc, :passkey],
        registration: :open

  `registration: :invite_only` admits only email addresses with a pending
  invitation. OpenID Connect is enabled only if it is listed and its provider
  is configured:

      config :refmd, :oidc,
        client_id: "...",
        client_secret: "...",
        base_url: "https://idp.example",
        redirect_uri: "https://refmd.example/auth/user/oidc/callback"
  """

  @all [:password, :email_code, :oidc, :passkey]

  @doc "Every login method the server supports."
  def all, do: @all

  @doc "The login methods enabled on this server."
  @spec enabled() :: [atom()]
  def enabled do
    :refmd
    |> Application.get_env(Refmd.Accounts, [])
    |> Keyword.get(:login_methods, [:password, :email_code])
    |> Enum.filter(&(&1 in @all))
    |> Enum.filter(&(&1 != :oidc or oidc_config() != nil))
  end

  @doc "Whether `method` is enabled."
  @spec enabled?(atom()) :: boolean()
  def enabled?(method), do: method in enabled()

  @doc "Whether registration is open, or restricted to invited email addresses."
  @spec registration() :: :open | :invite_only
  def registration do
    case Application.get_env(:refmd, Refmd.Accounts, [])[:registration] do
      :invite_only -> :invite_only
      _ -> :open
    end
  end

  @doc "The OpenID Connect provider settings, if complete."
  def oidc_config do
    config = Map.new(Application.get_env(:refmd, :oidc, []))
    required = [:client_id, :client_secret, :base_url, :redirect_uri]
    if Enum.all?(required, &is_binary(config[&1])), do: config, else: nil
  end
end
