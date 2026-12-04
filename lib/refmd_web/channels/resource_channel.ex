defmodule RefmdWeb.ResourceChannel do
  @moduledoc """
  Relays presence messages among the clients that have a resource open
  (`docs/sync.md`, section 10). Nothing is stored.

  The channel follows the workspace's authorization log and closes when its
  principal loses access: a member removed, or a guest's link revoked.
  """

  use Phoenix.Channel

  alias Refmd.Protocol
  alias Refmd.Sync.{Guests, Scopes}
  alias RefmdWeb.ScopeStream

  @per_second 20
  # A presence message is a signed cursor and selection; larger ones are
  # dropped.
  @max_message 16 * 1024
  @authorization_entry 16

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
    workspace == guest.workspace and link_active?(workspace, guest.link) and
      MapSet.member?(Guests.covered_resources(workspace, guest.link), resource)
  end

  defp entitled?(socket, workspace, _resource) do
    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        view
        |> Protocol.workspace_view_state()
        |> Map.fetch!(:members)
        |> Enum.any?(fn {member, _role, _permissions} -> member == socket.assigns.account end)

      _ ->
        false
    end
  end

  defp link_active?(workspace, link) do
    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        match?(
          %{revoked: false},
          Enum.find(Protocol.workspace_view_state(view).links, &(&1.link == link))
        )

      _ ->
        false
    end
  end

  @impl true
  def handle_in("presence", {:binary, message}, socket) when byte_size(message) <= @max_message do
    now = System.monotonic_time(:second)

    {second, count} =
      case socket.assigns.window do
        {^now, count} -> {now, count + 1}
        _ -> {now, 1}
      end

    if count <= @per_second, do: broadcast_from!(socket, "presence", {:binary, message})
    {:noreply, assign(socket, :window, {second, count})}
  end

  def handle_in(_event, _payload, socket), do: {:noreply, socket}

  @impl true
  def handle_info({:stored, entries}, socket) do
    {workspace, resource} = socket.assigns.presence

    if Enum.any?(entries, &(&1.type == @authorization_entry)) and
         not entitled?(socket, workspace, resource) do
      push(socket, "removed", %{})
      {:stop, :normal, socket}
    else
      {:noreply, socket}
    end
  end

  def handle_info(_message, socket), do: {:noreply, socket}
end
