defmodule RefmdWeb.UserSocket do
  @moduledoc """
  The WebSocket of accounts (`docs/sync.md`, section 2). A connection is
  authenticated by a socket token that names the account.
  """

  use Phoenix.Socket

  channel "account:*", RefmdWeb.AccountChannel
  channel "workspace:*", RefmdWeb.WorkspaceChannel
  channel "resource:*", RefmdWeb.ResourceChannel

  @impl true
  def connect(%{"token" => token}, socket, _connect_info) do
    case RefmdWeb.SocketToken.verify(token) do
      {:ok, account} -> {:ok, assign(socket, :account, account)}
      :error -> :error
    end
  end

  def connect(_params, _socket, _connect_info), do: :error

  @impl true
  def id(socket),
    do: "account_socket:" <> Base.url_encode64(socket.assigns.account, padding: false)
end
