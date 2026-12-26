defmodule RefmdWeb.LinkChannel do
  @moduledoc """
  The channel of a share link for its guests (`docs/sync.md`, section 9.3).

  A guest receives the authorization log, the link keys of its link and of
  every link that covers the same resources, excerpts of the resource key
  batches that name the resources its link keys cover, the content changes of
  those resources, the guest certificates and profiles of every link that
  covers them, and the guest key deliveries addressed to it.
  """

  use Phoenix.Channel

  alias Refmd.Sync.{Guests, ObjectType}
  alias RefmdWeb.{PrincipalLogs, ScopeStream}

  require ObjectType

  @impl true
  def join("link:" <> encoded, params, socket) do
    guest = socket.assigns.guest

    with [workspace64, link64] <- String.split(encoded, ":"),
         {:ok, workspace} <- ScopeStream.decode_id(workspace64),
         {:ok, link} <- ScopeStream.decode_id(link64),
         true <- workspace == guest.workspace and link == guest.link,
         true <- Guests.link_active?(workspace, link),
         :ok <- ScopeStream.check_v2_capability(workspace, params),
         :ok <- RefmdWeb.ChannelLimits.admit(socket, :joined) do
      socket =
        socket
        |> assign(:dag_v2, ScopeStream.client_dag_v2?(params))
        |> assign(:coverage, Guests.link_coverage(workspace, link))
        |> ScopeStream.start(
          :workspace,
          workspace,
          ScopeStream.after_position(params),
          &Guests.visible?(&1.assigns.coverage, guest, &2),
          &Guests.expand_for_guest(&1.assigns.coverage, &2)
        )
        |> PrincipalLogs.follow(PrincipalLogs.principals(workspace))

      {:ok, socket}
    else
      {:error, :upgrade_required} -> {:error, %{reason: "upgrade_required"}}
      _ -> {:error, %{reason: "forbidden"}}
    end
  end

  @impl true
  # Guests submit their profile, content changes, attachment manifests,
  # comments, activity entries, and notifications; never keys, entries, or
  # certificates.
  def handle_in("submit", {:binary, submission}, socket) do
    {:workspace, workspace} = socket.assigns.scope

    ScopeStream.submit_allowed(
      socket,
      :workspace,
      workspace,
      submission,
      nil,
      ObjectType.guest_types()
    )
  end

  def handle_in("account_records", {:binary, <<account::binary-size(16), from::64>>}, socket) do
    {:workspace, workspace} = socket.assigns.scope
    PrincipalLogs.reply(socket, workspace, account, from)
  end

  def handle_in(_event, _payload, socket), do: {:reply, {:error, %{reason: "invalid"}}, socket}

  @impl true
  def handle_info(:catch_up, socket) do
    socket = ScopeStream.catch_up(socket)
    if socket.assigns[:upgrade_required], do: {:stop, :normal, socket}, else: {:noreply, socket}
  end

  def handle_info({:account_updated, account}, socket),
    do: {:noreply, PrincipalLogs.updated(socket, account)}

  def handle_info({:stored, entries}, socket) do
    {:workspace, workspace} = socket.assigns.scope

    # New link keys change what the guest covers; a revocation ends the
    # channel.
    socket =
      if Enum.any?(entries, &(&1.type in [ObjectType.link_keys(), ObjectType.link_keys_v2()])) do
        assign(socket, :coverage, Guests.link_coverage(workspace, socket.assigns.guest.link))
      else
        socket
      end

    socket =
      socket
      |> ScopeStream.stored(entries)
      |> PrincipalLogs.follow(Enum.flat_map(entries, &Map.get(&1.summary, :accounts, [])))

    if socket.assigns[:upgrade_required] do
      {:stop, :normal, socket}
    else
      ScopeStream.check_revoked(socket, entries, fn ->
        Guests.link_active?(workspace, socket.assigns.guest.link)
      end)
    end
  end

  def handle_info(_message, socket), do: {:noreply, socket}
end
