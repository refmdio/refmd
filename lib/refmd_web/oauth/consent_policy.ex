defmodule RefmdWeb.OAuth.ConsentPolicy do
  @moduledoc """
  The resource owner of an authorization request is the user signed in to the
  browser session. A browser without a session is sent to the login page,
  which returns to the authorization request afterwards.

  The user approves every authorization request on a consent page. Without
  that, any program on the user's computer could obtain tokens silently by
  opening an authorization request in the browser while the user is signed
  in. The page's decision is kept in the session for this exact request for
  five minutes.
  """

  @behaviour AttestoPhoenix.ConsentPolicy

  import Plug.Conn

  @impl true
  def authenticate_resource_owner(conn, _request, _auth_opts) do
    conn = conn |> fetch_session() |> AshAuthentication.Plug.Helpers.retrieve_from_session(:refmd)

    case conn.assigns[:current_user] do
      %Refmd.Accounts.User{id: id} ->
        # The authorization time bounds the grant's refresh tokens when the
        # user signs out everywhere.
        {:authenticated,
         %{
           subject: Refmd.AuthZ.PrincipalStore.subject(id),
           auth_time: System.system_time(:second)
         }}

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
  def consent(conn, _request, subject) do
    conn = fetch_session(conn)
    digest = digest_of(conn.query_string)
    now = System.system_time(:second)

    case get_session(conn, :oauth_consent) do
      %{"digest" => ^digest, "decision" => "approve", "at" => at} when now - at < 300 ->
        {:consented, subject}

      %{"digest" => ^digest, "decision" => "deny"} ->
        {:denied, :access_denied}

      _ ->
        {:halt, RefmdWeb.ConsentController.ask(conn, digest)}
    end
  end

  @doc "Identifies an authorization request by its query string."
  def digest_of(query_string) do
    :crypto.hash(:sha256, query_string) |> Base.url_encode64(padding: false)
  end
end
