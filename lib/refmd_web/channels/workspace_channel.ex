defmodule RefmdWeb.WorkspaceChannel do
  @moduledoc """
  The channel of a workspace for the devices of its members
  (`docs/sync.md`, sections 4 and 5).
  """

  use Phoenix.Channel

  import Ecto.Query

  alias Refmd.Repo
  alias Refmd.Sync.{Codec, Memberships, ObjectType, Objects, Trash}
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
         :ok <- RefmdWeb.ChannelLimits.admit(socket, kind) do
      visible? = &visible?(&1, account)

      socket =
        socket
        |> ScopeStream.start(:workspace, workspace, ScopeStream.after_position(params), visible?)
        |> PrincipalLogs.follow(PrincipalLogs.principals(workspace))

      Phoenix.PubSub.subscribe(Refmd.PubSub, Trash.topic(workspace))
      send(self(), :trash_state)
      {:ok, socket}
    else
      {:error, :not_member, workspace} ->
        {:error, refusal(workspace, account, ScopeStream.after_position(params))}

      _ ->
        {:error, %{reason: "forbidden"}}
    end
  end

  # A device of a former member learns the entries up to the one that
  # removed its account, from its cursor, if its account was a member there
  # (`docs/sync.md`, section 4.1); anyone else is refused without more.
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
        %{reason: "forbidden"}
    end
  end

  # Members join; anyone may join a workspace that does not exist yet, to
  # submit its creation entry.
  # A workspace that does not exist yet may be joined to create it; its scope
  # server starts with the first submission.
  defp authorize(workspace, account) do
    if Objects.exists?(:workspace, workspace) do
      if Memberships.member?(workspace, account),
        do: {:ok, :joined},
        else: {:error, :not_member, workspace}
    else
      {:ok, :creating}
    end
  end

  # Guest certificates are stored only through guest registration, which
  # checks the link's access token, expiry, and guest limit, and excerpts
  # are made by the server.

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
    account = socket.assigns.account

    rows =
      from(o in "objects",
        where: o.scope_kind == "workspace" and o.scope_id == ^workspace and is_nil(o.deleted_at),
        where: o.position > ^cursor and fragment("? = ANY(?)", ^resource, o.resource_ids),
        where:
          is_nil(o.recipient_guest) and
            (is_nil(o.recipient_account) or o.recipient_account == ^account),
        order_by: o.position,
        limit: 1000,
        select: {o.id, o.position, fragment("octet_length(?)", o.bytes)}
      )
      |> Repo.all()

    {chosen, _} =
      Enum.reduce_while(rows, {[], 0}, fn {id, _position, size}, {chosen, total} ->
        if chosen != [] and total + size > 4 * 1024 * 1024,
          do: {:halt, {chosen, total}},
          else: {:cont, {[id | chosen], total + size}}
      end)

    objects =
      from(o in "objects",
        where: o.id in ^chosen,
        order_by: o.position,
        select: {o.position, o.stored_at, o.object_type, o.bytes}
      )
      |> Repo.all()
      |> Enum.map(fn {position, stored, type, bytes} ->
        {position, DateTime.to_unix(DateTime.from_naive!(stored, "Etc/UTC"), :millisecond), type,
         bytes}
      end)

    complete? = length(chosen) == length(rows) and length(rows) < 1000
    {:reply, {:ok, {:binary, Codec.encode_batch(objects, complete?)}}, socket}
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
  def handle_info(:catch_up, socket), do: {:noreply, ScopeStream.catch_up(socket)}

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

    # A principal removed by an entry loses the channel at once.
    if Enum.any?(entries, &(&1.type == ObjectType.authorization_entry())) and
         not still_member?(socket) do
      push(socket, "removed", %{})
      {:stop, :normal, socket}
    else
      {:noreply, socket}
    end
  end

  def handle_info(_message, socket), do: {:noreply, socket}

  defp still_member?(socket) do
    {:workspace, workspace} = socket.assigns.scope
    Memberships.member?(workspace, socket.assigns.account)
  end
end
