defmodule RefmdWeb.UserSocket do
  @moduledoc """
  The WebSocket of users (`docs/sync.md`, section 2). A connection is
  authenticated by a socket token, sent as the Phoenix authentication
  subprotocol of the WebSocket handshake or, failing that, as the `token`
  parameter. The socket carries the user and the account bound to the user
  when it connected, which is `nil` before the user's first client creates its
  account.
  """

  use Phoenix.Socket

  channel "account:*", RefmdWeb.AccountChannel
  channel "workspace:*", RefmdWeb.WorkspaceChannel
  channel "resource:*", RefmdWeb.ResourceChannel

  @impl true
  def connect(params, socket, connect_info) do
    token = connect_info[:auth_token] || params["token"]

    with {:ok, user_id} <- RefmdWeb.SocketToken.verify(token),
         {:ok, user} <- Refmd.Accounts.get_active_user(user_id) do
      {:ok, socket |> assign(:user_id, user.id) |> assign(:account, user.account_id)}
    else
      _ -> :error
    end
  end

  @impl true
  def id(socket), do: "user_socket:" <> socket.assigns.user_id
end
