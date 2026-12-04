defmodule RefmdWeb.ResourceChannel do
  @moduledoc """
  Relays presence messages among the clients that have a resource open
  (`docs/sync.md`, section 10). Nothing is stored.
  """

  use Phoenix.Channel

  alias Refmd.Protocol
  alias Refmd.Sync.Scopes
  alias RefmdWeb.ScopeStream

  @per_second 20

  # A user whose first client has not yet created its account has no
  # workspaces.
  @impl true
  def join("resource:" <> _encoded, _params, %{assigns: %{account: nil}}),
    do: {:error, %{reason: "forbidden"}}

  # A guest may join the resources its link covers while the link is active.
  def join("resource:" <> encoded, _params, %{assigns: %{guest: guest}} = socket) do
    with [workspace64, resource64] <- String.split(encoded, ":"),
         {:ok, workspace} <- ScopeStream.decode_id(workspace64),
         {:ok, resource} <- ScopeStream.decode_id(resource64),
         true <- workspace == guest.workspace,
         {:ok, view} when view != nil <- Scopes.view(:workspace, workspace),
         %{revoked: false} <-
           Enum.find(Protocol.workspace_view_state(view).links, &(&1.link == guest.link)),
         true <-
           MapSet.member?(Refmd.Sync.Guests.covered_resources(workspace, guest.link), resource) do
      {:ok, assign(socket, :window, {System.monotonic_time(:second), 0})}
    else
      _ -> {:error, %{reason: "forbidden"}}
    end
  end

  def join("resource:" <> encoded, _params, socket) do
    with [workspace64, resource64] <- String.split(encoded, ":"),
         {:ok, workspace} <- ScopeStream.decode_id(workspace64),
         {:ok, _resource} <- ScopeStream.decode_id(resource64),
         {:ok, view} when view != nil <- Scopes.view(:workspace, workspace),
         true <- member?(view, socket.assigns.account) do
      {:ok, assign(socket, :window, {System.monotonic_time(:second), 0})}
    else
      _ -> {:error, %{reason: "forbidden"}}
    end
  end

  defp member?(view, account) do
    view
    |> Protocol.workspace_view_state()
    |> Map.fetch!(:members)
    |> Enum.any?(fn {member, _role, _permissions} -> member == account end)
  end

  @impl true
  def handle_in("presence", {:binary, message}, socket) do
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
end
