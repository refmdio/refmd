defmodule RefmdWeb.ResourceChannel do
  @moduledoc """
  Relays presence messages among the clients that have a resource open
  (`docs/sync.md`, section 10). Nothing is stored.

  The channel follows the workspace's authorization log and closes when its
  principal loses access: a member removed, or a guest's link revoked.
  """

  use Phoenix.Channel

  alias Refmd.Sync.{Guests, Memberships, Scopes}
  alias RefmdWeb.ScopeStream

  @per_second 20
  # A presence message is a signed cursor and selection; larger ones are
  # dropped.
  @max_message 16 * 1024

  # A user whose first client has not yet created its account has no
  # workspaces.
  @impl true
  def join("resource:" <> _encoded, _params, %{assigns: %{account: nil}}),
    do: {:error, %{reason: "forbidden"}}

  def join("resource:" <> encoded, _params, socket) do
    with [workspace64, resource64] <- String.split(encoded, ":"),
         {:ok, workspace} <- ScopeStream.decode_id(workspace64),
         {:ok, resource} <- ScopeStream.decode_id(resource64),
         true <- entitled?(socket, workspace, resource),
         :ok <- RefmdWeb.ChannelLimits.admit(socket, :joined) do
      Phoenix.PubSub.subscribe(Refmd.PubSub, Scopes.topic(:workspace, workspace))
      Phoenix.PubSub.subscribe(Refmd.PubSub, Refmd.Federation.Presence.topic(workspace, resource))

      socket =
        socket
        |> assign(:presence, {workspace, resource})
        |> assign(:window, {System.monotonic_time(:second), 0})

      {:ok, socket}
    else
      _ -> {:error, %{reason: "forbidden"}}
    end
  end

  # A guest may join the resources its link covers while the link is active;
  # a member any resource of its workspace.
  defp entitled?(%{assigns: %{guest: guest}}, workspace, resource) do
    workspace == guest.workspace and Guests.link_active?(workspace, guest.link) and
      MapSet.member?(Guests.covered_resources(workspace, guest.link), resource)
  end

  defp entitled?(socket, workspace, _resource) do
    Memberships.member?(workspace, socket.assigns.account)
  end

  @impl true
  def handle_in("presence", {:binary, message}, socket) when byte_size(message) <= @max_message do
    now = System.monotonic_time(:second)

    {second, count} =
      case socket.assigns.window do
        {^now, count} -> {now, count + 1}
        _ -> {now, 1}
      end

    if count <= @per_second do
      broadcast_from!(socket, "presence", {:binary, message})
      {workspace, resource} = socket.assigns.presence
      Refmd.Federation.Presence.relay_outbound(workspace, resource, message)
    end

    {:noreply, assign(socket, :window, {second, count})}
  end

  def handle_in(_event, _payload, socket), do: {:noreply, socket}

  @impl true
  def handle_info({:federated_presence, bytes}, socket) do
    push(socket, "presence", {:binary, bytes})
    {:noreply, socket}
  end

  def handle_info({:stored, entries}, socket) do
    {workspace, resource} = socket.assigns.presence
    ScopeStream.check_revoked(socket, entries, fn -> entitled?(socket, workspace, resource) end)
  end

  def handle_info(_message, socket), do: {:noreply, socket}
end
