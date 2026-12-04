defmodule RefmdWeb.AuthController do
  @moduledoc """
  Completes sign-in through the OpenID Connect provider.
  """

  use RefmdWeb, :controller
  use AshAuthentication.Phoenix.Controller

  alias RefmdWeb.Session

  @impl true
  def success(conn, _activity, user, _token) do
    conn = Session.sign_in(conn, user)
    {path, conn} = Session.pop_return_to(conn)
    redirect(conn, to: path)
  end

  @impl true
  def failure(conn, _activity, _reason) do
    conn
    |> put_flash(:error, gettext("Sign-in with your organization failed."))
    |> redirect(to: ~p"/login")
  end

  @impl true
  def sign_out(conn, _params) do
    conn |> Session.sign_out() |> redirect(to: ~p"/login")
  end
end
