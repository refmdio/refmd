defmodule RefmdWeb.Session do
  @moduledoc """
  Browser sessions of signed-in users, and the page to return to after login.
  """

  use Gettext, backend: RefmdWeb.Gettext

  import Plug.Conn

  alias Refmd.Accounts.Tokens

  @doc """
  Plug that loads `:current_user` from the `"user_token"` session key when a
  live, unrevoked session token is present.
  """
  def load_current_user(conn, _opts \\ []) do
    user =
      case get_session(conn, "user_token") do
        token when is_binary(token) ->
          case Tokens.verify(token) do
            {:ok, user} -> user
            :error -> nil
          end

        _ ->
          nil
      end

    assign(conn, :current_user, user)
  end

  @doc """
  Signs `user` in, issuing a fresh stored session token. A disabled or
  unconfirmed user is not signed in, whichever method it used.
  """
  def sign_in(conn, %{disabled_at: %DateTime{}}) do
    Phoenix.Controller.put_flash(conn, :error, gettext("This account is disabled."))
  end

  def sign_in(conn, %{confirmed_at: nil}) do
    Phoenix.Controller.put_flash(conn, :error, gettext("Confirm your email address first."))
  end

  def sign_in(conn, user) do
    {:ok, token} = Tokens.issue(user)

    conn
    |> configure_session(renew: true)
    |> put_session("user_token", token)
    |> assign(:current_user, user)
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
      token when is_binary(token) -> Tokens.revoke(token)
      _ -> :ok
    end

    conn
    |> configure_session(drop: true)
    |> assign(:current_user, nil)
  end
end
