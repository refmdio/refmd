defmodule RefmdWeb.AuthController do
  @moduledoc """
  Initiates and completes external OAuth 2.0 / OpenID Connect sign-in
  (`:oidc` and `:github`) via `Refmd.Accounts.ExternalAuth`.
  """

  use RefmdWeb, :controller

  require Logger

  alias Refmd.Accounts
  alias Refmd.Accounts.{Config, ExternalAuth}
  alias RefmdWeb.Session

  @providers %{"oidc" => :oidc, "github" => :github}

  def request(conn, %{"provider" => provider}) do
    linking_user_id = get_session(conn, :linking_user_id)
    conn = delete_session(conn, :linking_user_id)

    with {:ok, strategy, canonical} <- enabled_strategy(provider),
         {:ok, %{url: url, session_params: session_params}} <-
           ExternalAuth.authorize_url(strategy) do
      oauth_params =
        %{
          "provider" => canonical,
          "params" => session_params
        }
        |> then(fn map ->
          if is_binary(linking_user_id),
            do: Map.put(map, "linking_user_id", linking_user_id),
            else: map
        end)

      conn
      |> put_session(:oauth_session_params, oauth_params)
      |> redirect(external: url)
    else
      {:error, :not_found} ->
        conn |> send_resp(404, "Not found") |> halt()

      {:error, reason} ->
        failure(conn, {strategy_name(provider), :request}, reason, is_binary(linking_user_id))
    end
  end

  def callback(conn, %{"provider" => provider} = params) do
    stored = get_session(conn, :oauth_session_params)

    linking_user_id =
      (is_map(stored) && stored["linking_user_id"]) || get_session(conn, :linking_user_id)

    conn = conn |> delete_session(:oauth_session_params) |> delete_session(:linking_user_id)

    with {:ok, strategy, canonical} <- enabled_strategy(provider),
         {:ok, session_params} <- extract_session_params(stored, canonical),
         {:ok, user} <-
           ExternalAuth.callback(strategy, params, session_params,
             linking_user_id: linking_user_id
           ) do
      complete_sign_in(conn, user, linking_user_id)
    else
      {:error, :email_mismatch} ->
        {path, conn} = Session.pop_return_to(conn)

        conn
        |> put_flash(
          :error,
          gettext("The external account email does not match your signed-in account.")
        )
        |> redirect(to: path)

      {:error, :not_found} ->
        conn |> send_resp(404, "Not found") |> halt()

      {:error, reason} ->
        failure(conn, {strategy_name(provider), :callback}, reason, is_binary(linking_user_id))
    end
  end

  def link(conn, %{"provider" => provider}) do
    case enabled_strategy(provider) do
      {:error, :not_found} ->
        conn |> send_resp(404, "Not found") |> halt()

      {:ok, _strategy, canonical} ->
        if is_nil(conn.assigns[:current_user]) do
          conn
          |> Session.put_return_to("/account/link/#{canonical}")
          |> redirect(to: ~p"/login")
        else
          conn
          |> put_session(:linking_user_id, conn.assigns.current_user.id)
          |> Session.put_return_to("/settings/account")
          |> redirect(to: "/auth/user/#{canonical}")
        end
    end
  end

  def link(conn, _params) do
    conn |> send_resp(404, "Not found") |> halt()
  end

  defp extract_session_params(%{"provider" => expected, "params" => params}, canonical)
       when expected == canonical and is_map(params),
       do: {:ok, params}

  defp extract_session_params(%{"provider" => _other}, _canonical),
    do: {:error, :provider_mismatch}

  defp extract_session_params(params, _canonical) when is_map(params),
    do: {:ok, params}

  defp extract_session_params(_, _), do: {:ok, %{}}

  defp enabled_strategy("oidc") do
    if Config.enabled?(:oidc) and Config.oidc_config() != nil,
      do: {:ok, :oidc, "oidc"},
      else: {:error, :not_found}
  end

  defp enabled_strategy("github") do
    if Config.enabled?(:github), do: {:ok, :github, "github"}, else: {:error, :not_found}
  end

  defp enabled_strategy("oidc:" <> slug), do: enabled_named_oidc(slug)
  defp enabled_strategy(slug) when is_binary(slug), do: enabled_named_oidc(slug)
  defp enabled_strategy(_), do: {:error, :not_found}

  defp enabled_named_oidc(slug) when is_binary(slug) do
    if Config.enabled?(:oidc) and Map.has_key?(Config.oidc_providers(), slug) do
      {:ok, {:oidc, slug}, slug}
    else
      {:error, :not_found}
    end
  end

  defp strategy_name(provider), do: Map.get(@providers, provider, provider)

  defp complete_sign_in(conn, user, linking_user_id) do
    if is_binary(linking_user_id) and linking_user_id != user.id do
      {path, conn} = Session.pop_return_to(conn)

      conn
      |> put_flash(
        :error,
        gettext("The external account email does not match your signed-in account.")
      )
      |> redirect(to: path)
    else
      # The provider verified the address; an unproven password is discarded.
      {:ok, user} =
        if user.confirmed_at,
          do: {:ok, user},
          else: Accounts.confirm_user(user, false)

      conn = Session.sign_in(conn, user)
      {path, conn} = Session.pop_return_to(conn)
      redirect(conn, to: path)
    end
  end

  defp failure(conn, activity, reason, linking?) do
    Logger.warning("External sign-in failed (#{inspect(activity)}): #{inspect(reason)}")
    linking? = linking? or is_binary(get_session(conn, :linking_user_id))
    conn = delete_session(conn, :linking_user_id)

    if linking? do
      {path, conn} = Session.pop_return_to(conn)

      conn
      |> put_flash(:error, gettext("Could not link the external sign-in provider."))
      |> redirect(to: path)
    else
      conn
      |> put_flash(:error, gettext("Sign-in with your organization failed."))
      |> redirect(to: ~p"/login")
    end
  end
end
