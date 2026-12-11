defmodule RefmdWeb.Session do
  @moduledoc """
  Browser sessions of signed-in users, and the page to return to after login.
  """

  use Gettext, backend: RefmdWeb.Gettext

  import Plug.Conn

  alias AshAuthentication.Plug.Helpers

  @doc """
  Signs `user` in, issuing a session token if the user has none yet. A
  disabled user is not signed in, whichever method it used.
  """
  def sign_in(conn, %{disabled_at: %DateTime{}}) do
    Phoenix.Controller.put_flash(conn, :error, gettext("This account is disabled."))
  end

  def sign_in(conn, %{confirmed_at: nil}) do
    Phoenix.Controller.put_flash(conn, :error, gettext("Confirm your email address first."))
  end

  def sign_in(conn, user) do
    user =
      case user.__metadata__[:token] do
        nil ->
          {:ok, token, _claims} = AshAuthentication.Jwt.token_for_user(user)
          Ash.Resource.put_metadata(user, :token, token)

        _ ->
          user
      end

    Helpers.store_in_session(conn, user)
  end

  @doc "Remembers a local path to return to after login."
  def put_return_to(conn, path) do
    if local_path?(path), do: put_session(conn, :return_to, path), else: conn
  end

  @doc "Takes the path to return to after login."
  def pop_return_to(conn) do
    path = get_session(conn, :return_to)
    {if(local_path?(path), do: path, else: "/"), delete_session(conn, :return_to)}
  end

  # A path on this server that stays on it once a browser parses it: not
  # scheme-relative, and without backslashes, tabs, or line breaks, which
  # browsers strip or treat as slashes ("/\t/evil.example" becomes
  # "//evil.example").
  @doc "Whether `path` is a safe local path on this server."
  def local_path?(path) when is_binary(path),
    do: Phoenix.URL.classify_local_path(path) == :ok

  def local_path?(_), do: false

  @doc "Signs the user out, revoking the session's token."
  def sign_out(conn) do
    case get_session(conn, "user_token") do
      token when is_binary(token) ->
        AshAuthentication.TokenResource.revoke(Refmd.Accounts.Token, token)

      _ ->
        :ok
    end

    conn |> configure_session(drop: true)
  end
end
