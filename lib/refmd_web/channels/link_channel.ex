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

  alias Refmd.Protocol
  alias Refmd.Sync.{Guests, Scopes}
  alias RefmdWeb.{PrincipalLogs, ScopeStream}

  @authorization_entry 16
  @resource_keys 19
  @resource_key_excerpt 20
  @link_keys 21
  @guest_certificate 22
  @guest_profile 23
  @guest_key_delivery 24
  @content [25, 26, 27, 28]

  @impl true
  def join("link:" <> encoded, params, socket) do
    guest = socket.assigns.guest

    with [workspace64, link64] <- String.split(encoded, ":"),
         {:ok, workspace} <- ScopeStream.decode_id(workspace64),
         {:ok, link} <- ScopeStream.decode_id(link64),
         true <- workspace == guest.workspace and link == guest.link,
         :ok <- active(workspace, link),
         :ok <- RefmdWeb.ChannelLimits.admit(socket, :joined) do
      socket =
        socket
        |> assign(:coverage, coverage(workspace, link))
        |> then(fn socket ->
          ScopeStream.start(
            socket,
            :workspace,
            workspace,
            ScopeStream.after_position(params),
            &visible?(socket_coverage(&1, socket), guest, &1),
            &expand(socket_coverage(&1, socket), &1)
          )
        end)
        |> PrincipalLogs.follow(PrincipalLogs.principals(workspace))

      {:ok, socket}
    else
      _ -> {:error, %{reason: "forbidden"}}
    end
  end

  # The coverage is read through the process dictionary, so that the filter
  # closures see updates made after the join.
  defp socket_coverage(_row, socket), do: Process.get(:coverage, socket.assigns.coverage)

  defp coverage(workspace, link) do
    resources = Guests.covered_resources(workspace, link)

    coverage = %{
      resources: resources,
      links: Guests.covering_links(workspace, resources),
      link: link
    }

    Process.put(:coverage, coverage)
    coverage
  end

  defp active(workspace, link) do
    with {:ok, view} when view != nil <- Scopes.view(:workspace, workspace),
         %{revoked: false} <-
           Enum.find(Protocol.workspace_view_state(view).links, &(&1.link == link)) do
      :ok
    else
      _ -> :error
    end
  end

  defp visible?(coverage, guest, row) do
    case row.object_type do
      @authorization_entry ->
        true

      # The link keys of every link that covers a resource of this link, so
      # that the guest can verify what the guests of those links sign.
      @link_keys ->
        MapSet.member?(coverage.links, row.link)

      @resource_keys ->
        Enum.any?(row.resource_ids, &MapSet.member?(coverage.resources, &1))

      type when type in [@guest_certificate, @guest_profile] ->
        MapSet.member?(coverage.links, row.link)

      @guest_key_delivery ->
        row.recipient_guest == guest.certificate

      type when type in @content ->
        MapSet.member?(coverage.resources, row.resource_id)

      _ ->
        false
    end
  end

  # Resource key batches are delivered as excerpts of the covered items.
  defp expand(coverage, %{object_type: @resource_keys} = row) do
    row.bytes
    |> Protocol.resource_key_excerpts(MapSet.to_list(coverage.resources))
    |> Enum.map(&%{row | object_type: @resource_key_excerpt, bytes: &1})
  end

  defp expand(_coverage, row), do: [row]

  @impl true
  # Guests submit their profile, content changes, comments, activity
  # entries, and notifications; never keys, entries, or certificates.
  # Attachments need chunk uploads, which guests cannot make.
  @guest_types [23, 25, 26, 28, 29, 30]

  def handle_in("submit", {:binary, submission}, socket) do
    {:workspace, workspace} = socket.assigns.scope
    ScopeStream.submit_allowed(socket, :workspace, workspace, submission, nil, @guest_types)
  end

  def handle_in("account_records", {:binary, <<account::binary-size(16), from::64>>}, socket) do
    {:workspace, workspace} = socket.assigns.scope
    PrincipalLogs.reply(socket, workspace, account, from)
  end

  def handle_in(_event, _payload, socket), do: {:reply, {:error, %{reason: "invalid"}}, socket}

  @impl true
  def handle_info(:catch_up, socket), do: {:noreply, ScopeStream.catch_up(socket)}

  def handle_info({:account_updated, account}, socket),
    do: {:noreply, PrincipalLogs.updated(socket, account)}

  def handle_info({:stored, entries}, socket) do
    {:workspace, workspace} = socket.assigns.scope

    # New link keys change what the guest covers; a revocation ends the
    # channel.
    if Enum.any?(entries, &(&1.type == @link_keys)) do
      socket = assign(socket, :coverage, coverage(workspace, socket.assigns.guest.link))
      Process.put(:coverage, socket.assigns.coverage)
    end

    socket =
      socket
      |> ScopeStream.stored(entries)
      |> PrincipalLogs.follow(Enum.flat_map(entries, &Map.get(&1.summary, :accounts, [])))

    if Enum.any?(entries, &(&1.type == @authorization_entry)) and
         active(workspace, socket.assigns.guest.link) != :ok do
      push(socket, "removed", %{})
      {:stop, :normal, socket}
    else
      {:noreply, socket}
    end
  end

  def handle_info(_message, socket), do: {:noreply, socket}
end
