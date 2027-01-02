defmodule Refmd.Accounts.ExternalAuth do
  @moduledoc """
  External OAuth 2.0 / OpenID Connect sign-in via Assent (`:oidc` and
  `:github`), linking verified external identities in `user_identities`.
  """

  import Ecto.Query

  alias Refmd.Accounts
  alias Refmd.Accounts.{Config, User, UserIdentity}
  alias Refmd.Repo

  @type provider :: :oidc | :github | {:oidc, String.t()}

  @doc "Builds the provider authorization redirect URL and session parameters."
  @spec authorize_url(provider()) ::
          {:ok, %{url: String.t(), session_params: map()}} | {:error, term()}
  def authorize_url(provider) do
    with {:ok, strategy, config} <- strategy_config(provider) do
      strategy.authorize_url(config)
    end
  end

  @doc """
  Completes the OAuth/OIDC callback, requires a verified email address, checks
  registration policy, and upserts the `User` and `UserIdentity`.
  """
  @spec callback(provider(), map(), map(), keyword()) :: {:ok, User.t()} | {:error, term()}
  def callback(provider, params, session_params, opts \\ [])

  def callback(provider, params, session_params, opts)
      when is_map(params) and is_map(session_params) do
    linking_user_id = Keyword.get(opts, :linking_user_id)

    with {:ok, strategy, config} <- strategy_config(provider),
         config = Keyword.put(config, :session_params, session_params),
         {:ok, %{user: user_info}} <- strategy.callback(config, params),
         {:ok, email} <- verified_email(user_info),
         {:ok, uid} <- extract_uid(user_info) do
      upsert_user_and_identity(identity_strategy(provider), uid, email, linking_user_id)
    end
  end

  def callback(_provider, _params, _session_params, _opts), do: {:error, :invalid_callback}

  defp identity_strategy(:oidc), do: "oidc"
  defp identity_strategy(:github), do: "github"
  defp identity_strategy({:oidc, slug}), do: "oidc:" <> slug

  defp strategy_config(:oidc), do: oidc_strategy_config(Config.oidc_config())
  defp strategy_config({:oidc, slug}), do: oidc_strategy_config(Config.oidc_config(slug))

  defp strategy_config(:github) do
    case Config.github_config() do
      %{client_id: cid, client_secret: secret, redirect_uri: redirect_uri} ->
        {:ok, Assent.Strategy.Github,
         [
           client_id: cid,
           client_secret: secret,
           redirect_uri: redirect_uri,
           http_adapter: Assent.HTTPAdapter.Req
         ]}

      nil ->
        {:error, :not_configured}
    end
  end

  defp strategy_config(_), do: {:error, :not_configured}

  defp oidc_strategy_config(%{
         client_id: cid,
         client_secret: secret,
         base_url: base_url,
         redirect_uri: redirect_uri
       }) do
    {:ok, Assent.Strategy.OIDC,
     [
       client_id: cid,
       client_secret: secret,
       base_url: base_url,
       redirect_uri: redirect_uri,
       authorization_params: [scope: "openid email profile"],
       nonce: true,
       http_adapter: Assent.HTTPAdapter.Req
     ]}
  end

  defp oidc_strategy_config(_), do: {:error, :not_configured}

  defp verified_email(%{"email" => email, "email_verified" => true})
       when is_binary(email) and email != "",
       do: {:ok, email}

  defp verified_email(_), do: {:error, :unverified_email}

  defp extract_uid(%{"sub" => sub}) when is_binary(sub) and sub != "", do: {:ok, sub}
  defp extract_uid(%{"sub" => sub}) when is_integer(sub), do: {:ok, Integer.to_string(sub)}
  defp extract_uid(_), do: {:error, :missing_uid}

  defp upsert_user_and_identity(strategy_name, uid, email, linking_user_id) do
    Repo.transaction(fn ->
      user =
        case {linking_user_id, find_user_by_identity(strategy_name, uid)} do
          {expected_id, %User{id: found_id}}
          when is_binary(expected_id) and found_id != expected_id ->
            Repo.rollback(:email_mismatch)

          {expected_id, %User{} = existing} when is_binary(expected_id) ->
            existing

          {expected_id, nil} when is_binary(expected_id) ->
            case Accounts.get_active_user(expected_id) do
              {:ok, %User{} = target} ->
                if String.downcase(to_string(target.email)) == String.downcase(email) do
                  target
                else
                  Repo.rollback(:email_mismatch)
                end

              _ ->
                Repo.rollback(:email_mismatch)
            end

          {nil, %User{} = existing} ->
            existing

          {nil, nil} ->
            case Accounts.register_without_password(email) do
              {:ok, user} -> user
              {:error, reason} -> Repo.rollback(reason)
            end
        end

      upsert_identity(user.id, strategy_name, uid)
      user
    end)
  end

  defp find_user_by_identity(strategy_name, uid) do
    from(u in User,
      join: i in UserIdentity,
      on: i.user_id == u.id,
      where: i.strategy == ^strategy_name and i.uid == ^uid
    )
    |> Repo.one()
  end

  # RefMD never calls external provider APIs after sign-in, so provider OAuth
  # access/refresh tokens are not persisted in plaintext.
  defp upsert_identity(user_id, strategy_name, uid) do
    identity = %UserIdentity{
      user_id: user_id,
      strategy: strategy_name,
      uid: uid,
      access_token: nil,
      access_token_expires_at: nil,
      refresh_token: nil
    }

    Repo.insert!(
      identity,
      on_conflict: [
        set: [
          user_id: user_id,
          access_token: nil,
          access_token_expires_at: nil,
          refresh_token: nil
        ]
      ],
      conflict_target: [:strategy, :uid]
    )
  end
end
