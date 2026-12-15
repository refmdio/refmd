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
  alias Refmd.Sync.{Guests, ObjectType, Scopes}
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
         :ok <- check_client_capabilities(workspace, params),
         :ok <- RefmdWeb.ChannelLimits.admit(socket, :joined) do
      socket =
        socket
        |> assign(:dag_v2, client_dag_v2?(params))
        |> assign(:coverage, coverage(workspace, link))
        |> ScopeStream.start(
          :workspace,
          workspace,
          ScopeStream.after_position(params),
          &visible?(&1.assigns.coverage, guest, &2),
          &expand(&1.assigns.coverage, &2)
        )
        |> PrincipalLogs.follow(PrincipalLogs.principals(workspace))

      {:ok, socket}
    else
      {:error, :upgrade_required} -> {:error, %{reason: "upgrade_required"}}
      _ -> {:error, %{reason: "forbidden"}}
    end
  end

  defp check_client_capabilities(workspace, params) do
    dag_v2? = client_dag_v2?(params)

    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        if Protocol.federated_workspace_view_state(view).is_v2 and not dag_v2? do
          {:error, :upgrade_required}
        else
          :ok
        end

      _ ->
        :ok
    end
  end

  defp client_dag_v2?(params) do
    case Map.get(params, "capabilities") do
      list when is_list(list) -> "dag_v2" in list
      _ -> false
    end
  end

  defp coverage(workspace, link) do
    resources = Guests.covered_resources(workspace, link)

    %{
      resources: resources,
      links: Guests.covering_links(workspace, resources),
      link: link
    }
  end

  defp visible?(coverage, guest, row) do
    case row.object_type do
      type when type in [ObjectType.authorization_entry(), ObjectType.authorization_entry_v2()] ->
        true

      # The link keys of every link that covers a resource of this link, so
      # that the guest can verify what the guests of those links sign.
      type when type in [ObjectType.link_keys(), ObjectType.link_keys_v2()] ->
        MapSet.member?(coverage.links, row.link)

      type when type in [ObjectType.resource_keys(), ObjectType.resource_keys_v2()] ->
        Enum.any?(row.resource_ids, &MapSet.member?(coverage.resources, &1))

      type
      when type in [
             ObjectType.guest_certificate(),
             ObjectType.guest_profile(),
             ObjectType.guest_profile_v2()
           ] ->
        MapSet.member?(coverage.links, row.link)

      type when type in [ObjectType.guest_key_delivery(), ObjectType.guest_key_delivery_v2()] ->
        row.recipient_guest == guest.certificate

      type when type in ObjectType.guest_content_types() ->
        MapSet.member?(coverage.resources, row.resource_id)

      _ ->
        false
    end
  end

  # Resource key batches are delivered as excerpts of the covered items.
  defp expand(coverage, %{object_type: ObjectType.resource_keys()} = row) do
    row.bytes
    |> Protocol.resource_key_excerpts(MapSet.to_list(coverage.resources))
    |> Enum.map(&%{row | object_type: ObjectType.resource_key_excerpt(), bytes: &1})
  end

  defp expand(coverage, %{object_type: ObjectType.resource_keys_v2()} = row) do
    row.bytes
    |> Protocol.resource_key_excerpts_v2(MapSet.to_list(coverage.resources))
    |> Enum.map(&%{row | object_type: ObjectType.resource_key_excerpt_v2(), bytes: &1})
  end

  defp expand(_coverage, row), do: [row]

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
        assign(socket, :coverage, coverage(workspace, socket.assigns.guest.link))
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
