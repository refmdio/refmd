defmodule Refmd.AuthZ.ConsentPolicy do
  @moduledoc """
  The resource owner of an authorization request is the user signed in to the
  browser session. A browser without a session is sent to the login page,
  which returns to the authorization request afterwards. The clients are the
  server's own applications, so a signed-in user's consent is implied.
  """

  @behaviour AttestoPhoenix.ConsentPolicy

  import Plug.Conn

  @impl true
  def authenticate_resource_owner(conn, _request, _auth_opts) do
    conn = conn |> fetch_session() |> AshAuthentication.Plug.Helpers.retrieve_from_session(:refmd)

    case conn.assigns[:current_user] do
      %Refmd.Accounts.User{id: id} ->
        {:authenticated, %{subject: Refmd.AuthZ.PrincipalStore.subject(id)}}

      _ ->
        return_to =
          conn.request_path <> if(conn.query_string == "", do: "", else: "?" <> conn.query_string)

        conn =
          conn
          |> Phoenix.Controller.redirect(
            to: "/login?" <> URI.encode_query(%{return_to: return_to})
          )
          |> halt()

        {:halt, conn}
    end
  end

  @impl true
  def consent(_conn, _request, subject), do: {:consented, subject}
end
