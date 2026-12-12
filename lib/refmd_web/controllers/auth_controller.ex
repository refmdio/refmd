defmodule RefmdWeb.AuthController do
  @moduledoc """
  Completes sign-in through the OpenID Connect provider.
  """

  use RefmdWeb, :controller
  use AshAuthentication.Phoenix.Controller

  require Logger

  alias RefmdWeb.Session

  def link(conn, %{"provider" => provider}) when provider in ["oidc", "github"] do
    strategy = String.to_existing_atom(provider)

    cond do
      not Refmd.Accounts.Methods.enabled?(strategy) ->
        conn |> send_resp(404, "Not found") |> halt()

      is_nil(conn.assigns[:current_user]) ->
        conn
        |> Session.put_return_to("/account/link/#{provider}")
        |> redirect(to: ~p"/login")

      true ->
        conn
        |> put_session(:linking_user_id, conn.assigns.current_user.id)
        |> Session.put_return_to("/settings/account")
        |> redirect(to: "/auth/user/#{provider}")
    end
  end

  def link(conn, _params) do
    conn |> send_resp(404, "Not found") |> halt()
  end

  @impl true
  def success(conn, _activity, user, _token) do
    linking_user_id = get_session(conn, :linking_user_id)
    conn = delete_session(conn, :linking_user_id)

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
          else: Refmd.Accounts.confirm_user(user, false, authorize?: false)

      conn = Session.sign_in(conn, user)
      {path, conn} = Session.pop_return_to(conn)
      redirect(conn, to: path)
    end
  end

  @impl true
  def failure(conn, activity, reason) do
    Logger.warning("External sign-in failed (#{inspect(activity)}): #{inspect(reason)}")
    linking? = is_binary(get_session(conn, :linking_user_id))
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

  @impl true
  def sign_out(conn, _params) do
    conn |> Session.sign_out() |> redirect(to: ~p"/login")
  end
end
