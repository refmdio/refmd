defmodule RefmdWeb.AuthController do
  @moduledoc """
  Completes sign-in through the OpenID Connect provider.
  """

  use RefmdWeb, :controller
  use AshAuthentication.Phoenix.Controller

  require Logger

  alias RefmdWeb.Session

  @impl true
  def success(conn, _activity, user, _token) do
    # The provider verified the address; an unproven password is discarded.
    {:ok, user} =
      if user.confirmed_at,
        do: {:ok, user},
        else: Refmd.Accounts.confirm_user(user, false, authorize?: false)

    conn = Session.sign_in(conn, user)
    {path, conn} = Session.pop_return_to(conn)
    redirect(conn, to: path)
  end

  @impl true
  def failure(conn, activity, reason) do
    Logger.warning("External sign-in failed (#{inspect(activity)}): #{inspect(reason)}")

    conn
    |> put_flash(:error, gettext("Sign-in with your organization failed."))
    |> redirect(to: ~p"/login")
  end

  @impl true
  def sign_out(conn, _params) do
    conn |> Session.sign_out() |> redirect(to: ~p"/login")
  end
end
