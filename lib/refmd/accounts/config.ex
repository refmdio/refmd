defmodule Refmd.Accounts.Config do
  @moduledoc """
  Operator configuration for login methods, registration policy, and external
  OAuth/OIDC identity providers (requirements F-ACCT-1 and F-ACCT-3).

      config :refmd, Refmd.Accounts,
        login_methods: [:password, :email_code, :oidc, :passkey],
        registration: :open

  `registration: :invite_only` admits only email addresses with a pending
  invitation. OpenID Connect and GitHub are enabled only when listed and
  completely configured.
  """

  @all [:password, :email_code, :oidc, :github, :passkey]

  @doc "The login methods enabled on this server."
  @spec enabled() :: [atom()]
  def enabled do
    :refmd
    |> Application.get_env(Refmd.Accounts, [])
    |> Keyword.get(:login_methods, [:password, :email_code])
    |> Enum.filter(&(&1 in @all))
    |> Enum.filter(&(&1 != :oidc or oidc_config() != nil or map_size(oidc_providers()) > 0))
    |> Enum.filter(&(&1 != :github or github_config() != nil))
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

  @doc "The primary OpenID Connect provider settings, if complete."
  def oidc_config do
    config = Map.new(Application.get_env(:refmd, :oidc, []))
    required = [:client_id, :client_secret, :base_url, :redirect_uri]
    if Enum.all?(required, &is_binary(config[&1])), do: config, else: nil
  end

  @doc """
  Additional named OpenID Connect providers configured via
  `config :refmd, :oidc_providers` (or `REFMD_OIDC_PROVIDERS` JSON).

  Returns a map of lowercase slug -> normalized provider config map.
  """
  @spec oidc_providers() :: %{optional(String.t()) => map()}
  def oidc_providers do
    required = [:client_id, :client_secret, :base_url, :redirect_uri]

    Application.get_env(:refmd, :oidc_providers, %{})
    |> Enum.reduce(%{}, fn {slug, raw}, acc ->
      key = slug |> to_string() |> String.trim() |> String.downcase()
      cfg = normalize_oidc_entry(raw)

      if Regex.match?(~r/\A[a-z0-9][a-z0-9_-]{0,31}\z/, key) and
           key not in ["oidc", "github"] and
           Enum.all?(required, &(is_binary(cfg[&1]) and cfg[&1] != "")) do
        Map.put(acc, key, cfg)
      else
        acc
      end
    end)
  end

  @doc "Looks up a named OIDC provider (`\"oidc\"` for the default, or a configured slug)."
  @spec oidc_config(String.t()) :: map() | nil
  def oidc_config("oidc"), do: oidc_config()

  def oidc_config(slug) when is_binary(slug) do
    Map.get(oidc_providers(), String.downcase(String.trim(slug)))
  end

  @doc "Lists all enabled OIDC providers (default `:oidc` plus any named `oidc_providers`)."
  @spec enabled_oidc_providers() :: [%{id: String.t(), icon: atom(), name: String.t() | nil}]
  def enabled_oidc_providers do
    if enabled?(:oidc) do
      default =
        case oidc_config() do
          nil -> []
          cfg -> [Map.put(brand_oidc(cfg), :id, "oidc")]
        end

      extra =
        oidc_providers()
        |> Enum.sort_by(&elem(&1, 0))
        |> Enum.map(fn {slug, cfg} ->
          branded = brand_oidc(cfg)
          %{id: slug, icon: branded.icon, name: branded.name || String.capitalize(slug)}
        end)

      default ++ extra
    else
      []
    end
  end

  defp normalize_oidc_entry(%{} = raw) do
    %{
      client_id: raw[:client_id] || raw["client_id"],
      client_secret: raw[:client_secret] || raw["client_secret"],
      base_url: raw[:base_url] || raw["base_url"],
      redirect_uri: raw[:redirect_uri] || raw["redirect_uri"],
      name: raw[:name] || raw["name"]
    }
  end

  defp normalize_oidc_entry(list) when is_list(list), do: normalize_oidc_entry(Map.new(list))
  defp normalize_oidc_entry(_), do: %{}

  defp brand_oidc(%{base_url: base_url} = config) do
    custom_name =
      case config[:name] do
        name when is_binary(name) and name != "" -> String.trim(name)
        _ -> nil
      end

    if google_issuer?(base_url) do
      %{icon: :google, name: custom_name || "Google"}
    else
      %{icon: :organization, name: custom_name}
    end
  end

  @doc "The GitHub OAuth2 provider settings, if complete."
  def github_config do
    config = Map.new(Application.get_env(:refmd, :github, []))
    required = [:client_id, :client_secret, :redirect_uri]
    if Enum.all?(required, &is_binary(config[&1])), do: config, else: nil
  end

  @doc """
  Visual branding for the configured OIDC provider (`:google` or `:organization`),
  derived from `REFMD_OIDC_BASE_URL` and optional `REFMD_OIDC_NAME`.
  """
  def oidc_provider do
    case oidc_config() do
      %{base_url: base_url} = config ->
        custom_name =
          case config[:name] do
            name when is_binary(name) and name != "" -> String.trim(name)
            _ -> nil
          end

        if google_issuer?(base_url) do
          %{icon: :google, name: custom_name || "Google"}
        else
          %{icon: :organization, name: custom_name}
        end

      nil ->
        %{icon: :organization, name: nil}
    end
  end

  defp google_issuer?(url) when is_binary(url) do
    case URI.parse(url) do
      %URI{host: host} when is_binary(host) ->
        String.downcase(host) == "accounts.google.com"

      _ ->
        false
    end
  end
end
