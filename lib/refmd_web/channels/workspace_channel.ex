defmodule RefmdWeb.WorkspaceChannel do
  @moduledoc """
  The channel of a workspace for the devices of its members
  (`docs/sync.md`, sections 4 and 5).
  """

  use Phoenix.Channel

  alias Refmd.Protocol
  alias Refmd.Sync.{Codec, Memberships, ObjectType, Objects, Scopes, Trash}
  alias RefmdWeb.{PrincipalLogs, ScopeStream}

  require ObjectType

  # A user whose first client has not yet created its account has no
  # workspaces.
  @impl true
  def join("workspace:" <> _encoded, _params, %{assigns: %{account: nil}}),
    do: {:error, %{reason: "forbidden"}}

  def join("workspace:" <> encoded, params, socket) do
    account = socket.assigns.account

    with {:ok, workspace} <- ScopeStream.decode_id(encoded),
         {:ok, kind} <- authorize(workspace, account),
         :ok <- check_client_capabilities(workspace, kind, params),
         :ok <- RefmdWeb.ChannelLimits.admit(socket, kind) do
      visible? = &visible?(&1, account)
      dag_v2? = client_dag_v2?(params)

      socket =
        socket
        |> assign(:dag_v2, dag_v2?)
        |> ScopeStream.start(:workspace, workspace, ScopeStream.after_position(params), visible?)
        |> PrincipalLogs.follow(PrincipalLogs.principals(workspace))

      Phoenix.PubSub.subscribe(Refmd.PubSub, Trash.topic(workspace))
      send(self(), :trash_state)
      {:ok, socket}
    else
      {:error, :upgrade_required} ->
        {:error, %{reason: "upgrade_required"}}

      {:error, :not_member, workspace} ->
        {:error, refusal(workspace, account, ScopeStream.after_position(params))}

      _ ->
        {:error, %{reason: "forbidden"}}
    end
  end

  # Prevents v1 clients from joining a v2 DAG workspace and corrupting their
  # local cursor via `ObjectBatch::decode_lossy` (`design_spec.md` §2.4).
  defp check_client_capabilities(_workspace, :creating, _params), do: :ok

  defp check_client_capabilities(workspace, :joined, params) do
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

  # A device of a former member learns the entries up to the one that
  # removed its account, from its cursor, if its account was a member there
  # (`docs/sync.md`, section 4.1); anyone else is refused without more.
  # Also serves 30-day removal proofs when the last local member left and the
  # workspace's local objects were hard-deleted (`design_spec.md` §3.4).
  defp refusal(workspace, account, cursor) do
    case Refmd.Sync.Removal.after_cursor(workspace, account, cursor) do
      {entries, accounts} ->
        %{
          reason: "removed",
          entries: Base.encode64(entries),
          accounts:
            Enum.map(accounts, fn {id, records} ->
              %{account: Base.url_encode64(id, padding: false), records: Base.encode64(records)}
            end)
        }

      nil ->
        case Refmd.Federation.Sync.stored_removal_proof(workspace, account) do
          %{entries: entries, accounts: accounts} when cursor > 0 ->
            %{
              reason: "removed",
              entries: Base.encode64(entries),
              accounts: accounts
            }

          _ ->
            %{reason: "forbidden"}
        end
    end
  end

  # Members join; anyone may join a workspace that does not exist yet to submit
  # its creation entry (its scope server starts with the first submission).
  defp authorize(workspace, account) do
    if Objects.exists?(:workspace, workspace) do
      if Memberships.member?(workspace, account),
        do: {:ok, :joined},
        else: {:error, :not_member, workspace}
    else
      {:ok, :creating}
    end
  end

  @doc """
  Whether a member's device receives a stored object (`docs/sync.md`, section
  5): everything but what is addressed to other accounts or to guests. Guest
  certificates name their guest, but every member needs them to verify the
  guests' changes and to send them keys.
  """
  def visible?(object, account) do
    (object.recipient_guest == nil or object.object_type == ObjectType.guest_certificate()) and
      object.recipient_account in [nil, account]
  end

  @impl true
  def handle_in("submit", {:binary, submission}, socket) do
    {:workspace, workspace} = socket.assigns.scope
    account = socket.assigns.account

    ScopeStream.submit_allowed(
      socket,
      :workspace,
      workspace,
      submission,
      account,
      ObjectType.member_types()
    )
  end

  def handle_in("account_records", {:binary, <<account::binary-size(16), from::64>>}, socket) do
    {:workspace, workspace} = socket.assigns.scope

    PrincipalLogs.reply(socket, workspace, account, from)
  end

  # The retained objects of one resource after `after`, at most about 4 MiB
  # per reply; `caught_up` is set when no more remain.
  def handle_in("resource", {:binary, <<resource::binary-size(16)>>}, socket),
    do: handle_in("resource", {:binary, <<resource::binary, 0::64>>}, socket)

  def handle_in("resource", {:binary, <<resource::binary-size(16), cursor::64>>}, socket) do
    {:workspace, workspace} = socket.assigns.scope

    {objects, complete?} =
      Objects.resource_page(workspace, socket.assigns.account, resource, cursor)

    v2_types = ObjectType.v2_workspace_types()

    if not Map.get(socket.assigns, :dag_v2, false) and
         Enum.any?(objects, fn {_pos, _at, type, _bytes} -> type in v2_types end) do
      {:reply, {:error, %{reason: "upgrade_required"}}, socket}
    else
      {:reply, {:ok, {:binary, Codec.encode_batch(objects, complete?)}}, socket}
    end
  end

  # Trash state for the trash retention period (docs/sync.md, section 8.4),
  # changed only by requests signed by a device holding the permission.
  def handle_in(event, {:binary, request}, socket) when event in ["trash", "restore", "purge"] do
    {:workspace, workspace} = socket.assigns.scope
    operation = String.to_existing_atom(event)

    case Refmd.Sync.ServerRequests.accept(request, [operation]) do
      {:ok, %{workspace: ^workspace, account: account, resource: resource}} ->
        case Trash.apply_operation(operation, workspace, resource, account) do
          :ok -> {:reply, {:ok, %{}}, socket}
          {:error, :not_found} -> {:reply, {:error, %{reason: "invalid"}}, socket}
        end

      {:ok, _other_workspace} ->
        {:reply, {:error, %{reason: "invalid"}}, socket}

      {:error, reason} ->
        {:reply, {:error, %{reason: to_string(reason)}}, socket}
    end
  end

  def handle_in(_event, _payload, socket), do: {:reply, {:error, %{reason: "invalid"}}, socket}

  # Members see every trash marker, with the account that set it, so that
  # their clients restore resources whose signed metadata is not in the
  # trash (docs/sync.md, section 8.4).
  defp push_trash_state(socket) do
    {:workspace, workspace} = socket.assigns.scope
    encode = &Base.url_encode64(&1, padding: false)

    trashed =
      workspace
      |> Trash.list()
      |> Enum.map(fn %{resource: resource, since_ms: since_ms, by: by} ->
        %{
          resource: encode.(resource),
          since: since_ms,
          by: by && encode.(by)
        }
      end)

    push(socket, "trash_state", %{trashed: trashed})
  end

  @impl true
  def handle_info(:catch_up, socket) do
    socket = ScopeStream.catch_up(socket)
    if socket.assigns[:upgrade_required], do: {:stop, :normal, socket}, else: {:noreply, socket}
  end

  def handle_info(:trash_state, socket) do
    push_trash_state(socket)
    {:noreply, socket}
  end

  def handle_info({:account_updated, account}, socket),
    do: {:noreply, PrincipalLogs.updated(socket, account)}

  def handle_info({:stored, entries}, socket) do
    socket =
      socket
      |> ScopeStream.stored(entries)
      |> PrincipalLogs.follow(Enum.flat_map(entries, &Map.get(&1.summary, :accounts, [])))

    if socket.assigns[:upgrade_required] do
      {:stop, :normal, socket}
    else
      # A principal removed by an entry loses the channel at once.
      ScopeStream.check_revoked(socket, entries, fn -> still_member?(socket) end)
    end
  end

  def handle_info(_message, socket), do: {:noreply, socket}

  defp still_member?(socket) do
    {:workspace, workspace} = socket.assigns.scope
    Memberships.member?(workspace, socket.assigns.account)
  end
end
