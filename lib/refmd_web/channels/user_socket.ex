defmodule RefmdWeb.UserSocket do
  @moduledoc """
  The WebSocket of users (`docs/sync.md`, section 2). A connection is
  authenticated by a socket token, sent as the Phoenix authentication
  subprotocol of the WebSocket handshake, so that it never appears in URLs or
  access logs. The socket carries the user and the account bound to the user
  when it connected, which is `nil` before the user's first client creates its
  account.
  """

  use Phoenix.Socket

  channel "account:*", RefmdWeb.AccountChannel
  channel "workspace:*", RefmdWeb.WorkspaceChannel
  channel "resource:*", RefmdWeb.ResourceChannel

  @impl true
  def connect(_params, socket, connect_info) do
    with token when is_binary(token) <- connect_info[:auth_token],
         {:ok, user_id, issued} <- RefmdWeb.SocketToken.verify_issued(token),
         {:ok, user} <- Refmd.Accounts.get_active_user(user_id),
         false <- Refmd.Accounts.SignOut.revoked?(user, issued) do
      {:ok, socket |> assign(:user_id, user.id) |> assign(:account, user.account_id)}
    else
      _ -> :error
    end
  end

  @impl true
  def id(socket), do: Refmd.Accounts.SignOut.user_topic(socket.assigns.user_id)
end
