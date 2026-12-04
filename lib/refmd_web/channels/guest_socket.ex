defmodule RefmdWeb.GuestSocket do
  @moduledoc """
  The WebSocket of guests (`docs/sync.md`, sections 2 and 9). A connection is
  authenticated by the guest token issued at registration.
  """

  use Phoenix.Socket

  channel "link:*", RefmdWeb.LinkChannel
  channel "resource:*", RefmdWeb.ResourceChannel

  @impl true
  def connect(params, socket, connect_info) do
    token = connect_info[:auth_token] || params["token"]

    with true <- is_binary(token),
         {:ok, {workspace, link, certificate}} <- RefmdWeb.GuestToken.verify(token) do
      {:ok, assign(socket, guest: %{workspace: workspace, link: link, certificate: certificate})}
    else
      _ -> :error
    end
  end

  @impl true
  def id(socket),
    do: "guest_socket:" <> Base.url_encode64(socket.assigns.guest.certificate, padding: false)
end
