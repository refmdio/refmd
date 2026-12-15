defmodule RefmdWeb.Plugs.ApiUser do
  @moduledoc """
  Authenticates API requests by the browser session cookie (regular or DBSC
  device-bound) or by a DPoP sender-constrained OAuth 2.0 access token of a
  native or command-line client, and assigns `:current_user`. Requests without
  either receive 401.
  """

  @behaviour Plug

  import Plug.Conn

  @impl true
  def init(opts), do: opts

  @impl true
  def call(%{assigns: %{current_user: %Refmd.Accounts.User{}}} = conn, _opts) do
    assign(conn, :api_auth_method, :cookie)
  end

  def call(conn, _opts) do
    case get_req_header(conn, "authorization") do
      [] ->
        conn
        |> put_resp_content_type("application/json")
        |> send_resp(401, ~s({"error":"unauthenticated"}))
        |> halt()

      _present ->
        case RefmdWeb.OAuth.authenticate_api_conn(conn) do
          {:ok, conn, user} ->
            conn
            |> assign(:current_user, user)
            |> assign(:api_auth_method, :oauth_dpop)

          {:halt, conn} ->
            conn
        end
    end
  end
end
