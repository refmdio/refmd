defmodule RefmdWeb.PasskeyController do
  @moduledoc """
  JSON endpoints of the passkey ceremonies, called by the login page and by
  the client's account settings. The challenge of a ceremony is kept in the
  session between its two requests.
  """

  use RefmdWeb, :controller

  alias Refmd.Accounts.{Methods, Passkeys}
  alias RefmdWeb.Session

  def registration_options(conn, _params) do
    with true <- Methods.enabled?(:passkey),
         %{} = user <- conn.assigns[:current_user] do
      {challenge, options} = Passkeys.registration_options(user, origin())
      conn |> put_session(:passkey_challenge, challenge) |> json(%{publicKey: options})
    else
      _ -> forbidden(conn)
    end
  end

  def register(conn, %{"response" => response}) do
    with true <- Methods.enabled?(:passkey),
         %{} = user <- conn.assigns[:current_user],
         %Wax.Challenge{} = challenge <- get_session(conn, :passkey_challenge),
         {:ok, _passkey} <- Passkeys.register(user, challenge, response) do
      conn |> delete_session(:passkey_challenge) |> json(%{})
    else
      _ -> conn |> delete_session(:passkey_challenge) |> forbidden()
    end
  end

  def authentication_options(conn, _params) do
    if Methods.enabled?(:passkey) do
      {challenge, options} = Passkeys.authentication_options(origin())
      conn |> put_session(:passkey_challenge, challenge) |> json(%{publicKey: options})
    else
      forbidden(conn)
    end
  end

  def authenticate(conn, params) do
    with true <- Methods.enabled?(:passkey),
         %Wax.Challenge{} = challenge <- get_session(conn, :passkey_challenge),
         {:ok, user} <- Passkeys.authenticate(challenge, params) do
      conn = conn |> delete_session(:passkey_challenge) |> Session.sign_in(user)
      {path, conn} = Session.pop_return_to(conn)
      json(conn, %{redirect: path})
    else
      _ -> conn |> delete_session(:passkey_challenge) |> forbidden()
    end
  end

  defp origin, do: RefmdWeb.Endpoint.url()

  defp forbidden(conn), do: conn |> put_status(403) |> json(%{error: "forbidden"})
end
