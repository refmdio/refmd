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

  @all [:password, :email_code, :oidc, :github, :passkey]

  @doc "The login methods enabled on this server."
  @spec enabled() :: [atom()]
  def enabled do
    :refmd
    |> Application.get_env(Refmd.Accounts, [])
    |> Keyword.get(:login_methods, [:password, :email_code])
    |> Enum.filter(&(&1 in @all))
    |> Enum.filter(&(&1 != :oidc or oidc_config() != nil))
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

  @doc "The OpenID Connect provider settings, if complete."
  def oidc_config do
    config = Map.new(Application.get_env(:refmd, :oidc, []))
    required = [:client_id, :client_secret, :base_url, :redirect_uri]
    if Enum.all?(required, &is_binary(config[&1])), do: config, else: nil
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

  @doc "The external OAuth/OIDC strategies linked to `user` (e.g. `[\"github\", \"oidc\"]`)."
  @spec linked_providers(Refmd.Accounts.User.t()) :: [String.t()]
  def linked_providers(%Refmd.Accounts.User{id: user_id}) do
    require Ash.Query

    Refmd.Accounts.UserIdentity
    |> Ash.Query.filter(user_id == ^user_id)
    |> Ash.Query.select([:strategy])
    |> Ash.read!(authorize?: false)
    |> Enum.map(& &1.strategy)
    |> Enum.uniq()
    |> Enum.sort()
  end

  @doc """
  Checks whether `user` will still have at least one enabled sign-in method
  after removing `removing` (`:password`, `{:passkey, id}`, or
  `{:identity, strategy}`).
  """
  @spec can_remove_method?(
          Refmd.Accounts.User.t(),
          :password | {:passkey, String.t()} | {:identity, String.t()}
        ) :: :ok | {:error, :last_method}
  def can_remove_method?(%Refmd.Accounts.User{} = user, removing) do
    enabled_set = MapSet.new(enabled())

    password_count =
      if MapSet.member?(enabled_set, :password) and
           Refmd.Accounts.Password.has_password?(user) and
           removing != :password,
         do: 1,
         else: 0

    passkey_count =
      if MapSet.member?(enabled_set, :passkey) do
        total = Refmd.Accounts.Passkeys.count_for_user(user)
        if match?({:passkey, _}, removing), do: max(total - 1, 0), else: total
      else
        0
      end

    identity_count =
      linked_providers(user)
      |> Enum.count(fn strategy ->
        atom =
          case strategy do
            "oidc" -> :oidc
            "github" -> :github
            _ -> nil
          end

        atom != nil and MapSet.member?(enabled_set, atom) and removing != {:identity, strategy}
      end)

    email_code_count = if MapSet.member?(enabled_set, :email_code), do: 1, else: 0

    if password_count + passkey_count + identity_count + email_code_count > 0 do
      :ok
    else
      {:error, :last_method}
    end
  end

  @doc "Unlinks an OIDC or GitHub external identity from `user`."
  @spec unlink_provider(Refmd.Accounts.User.t(), String.t()) ::
          :ok | {:error, :invalid | :not_found | :last_method}
  def unlink_provider(%Refmd.Accounts.User{id: user_id} = user, provider)
      when provider in ["oidc", "github"] do
    require Ash.Query

    with :ok <- can_remove_method?(user, {:identity, provider}) do
      identities =
        Refmd.Accounts.UserIdentity
        |> Ash.Query.filter(user_id == ^user_id and strategy == ^provider)
        |> Ash.read!(authorize?: false)

      if identities == [] do
        {:error, :not_found}
      else
        Enum.each(identities, &Ash.destroy!(&1, authorize?: false))
        :ok
      end
    end
  end

  def unlink_provider(_user, _provider), do: {:error, :invalid}
end
