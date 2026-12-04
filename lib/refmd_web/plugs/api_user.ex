defmodule RefmdWeb.Plugs.ApiUser do
  @moduledoc """
  Authenticates API requests by the session cookie of the web client or by an
  `Authorization: Bearer` access token of a native or command-line client, and
  assigns `:current_user`. Requests without either receive 401.
  """

  @behaviour Plug

  import Plug.Conn

  @impl true
  def init(opts), do: opts

  @impl true
  def call(%{assigns: %{current_user: %Refmd.Accounts.User{}}} = conn, _opts), do: conn

  def call(conn, _opts) do
    case RefmdWeb.AccessTokens.user_from_bearer(conn) do
      {:ok, user} ->
        assign(conn, :current_user, user)

      :error ->
        conn
        |> put_resp_content_type("application/json")
        |> send_resp(401, ~s({"error":"unauthenticated"}))
        |> halt()
    end
  end
end
