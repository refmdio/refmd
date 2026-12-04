defmodule RefmdWeb.WorkspaceChannel do
  @moduledoc """
  The channel of a workspace for the devices of its members
  (`docs/sync.md`, sections 4 and 5).
  """

  use Phoenix.Channel

  import Ecto.Query

  alias Refmd.Protocol
  alias Refmd.Repo
  alias Refmd.Sync.{Codec, Scopes}
  alias RefmdWeb.ScopeStream

  @authorization_entry 16
  @account_record 1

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
      visible? = fn object ->
        object.recipient_guest == nil and object.recipient_account in [nil, account]
      end

      socket =
        socket
        |> ScopeStream.start(:workspace, workspace, ScopeStream.after_position(params), visible?)
        |> assign(:record_counts, %{})
        |> follow_accounts(principals(workspace))

      Phoenix.PubSub.subscribe(Refmd.PubSub, trash_topic(workspace))
      send(self(), :trash_state)
      {:ok, socket}
    else
      _ -> {:error, %{reason: "forbidden"}}
    end
  end

  # Members join; anyone may join a workspace that does not exist yet, to
  # submit its creation entry.
  # A workspace that does not exist yet may be joined to create it; its scope
  # server starts with the first submission.
  defp authorize(workspace, account) do
    if exists?(workspace) do
      case Scopes.view(:workspace, workspace) do
        {:ok, view} when view != nil ->
          if member?(view, account), do: {:ok, :joined}, else: :error

        _ ->
          :error
      end
    else
      {:ok, :creating}
    end
  end

  defp exists?(workspace) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
      select: 1,
      limit: 1
    )
    |> Repo.exists?()
  end

  defp member?(view, account) do
    view
    |> Protocol.workspace_view_state()
    |> Map.fetch!(:members)
    |> Enum.any?(fn {member, _role, _permissions} -> member == account end)
  end

  @impl true
  # Guest certificates are stored only through guest registration, which
  # checks the link's access token, expiry, and guest limit, and excerpts
  # are made by the server.
  @member_types [16, 17, 18, 19, 21, 23, 24, 25, 26, 27, 28, 29, 30]

  def handle_in("submit", {:binary, submission}, socket) do
    {:workspace, workspace} = socket.assigns.scope
    account = socket.assigns.account
    ScopeStream.submit_allowed(socket, :workspace, workspace, submission, account, @member_types)
  end

  def handle_in("account_records", {:binary, <<account::binary-size(16), from::64>>}, socket) do
    {:workspace, workspace} = socket.assigns.scope

    if principal?(workspace, account) do
      records = account_records(account, from)
      {:reply, {:ok, {:binary, Codec.encode_batch(records, true)}}, socket}
    else
      {:reply, {:error, %{reason: "forbidden"}}, socket}
    end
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

  # Trash state for the trash retention period (docs/sync.md, section 8.4).
  # Permission bits: delete is bit 1, purge is bit 2.
  def handle_in(event, {:binary, <<resource::binary-size(16)>>}, socket)
      when event in ["trash", "restore", "purge"] do
    {:workspace, workspace} = socket.assigns.scope
    bit = if event == "purge", do: 2, else: 1

    cond do
      not permitted?(workspace, socket.assigns.account, bit) ->
        {:reply, {:error, %{reason: "forbidden"}}, socket}

      not resource?(workspace, resource) ->
        {:reply, {:error, %{reason: "invalid"}}, socket}

      true ->
        apply_trash(event, workspace, resource, socket.assigns.account)
        Phoenix.PubSub.broadcast(Refmd.PubSub, trash_topic(workspace), :trash_state)
        {:reply, {:ok, %{}}, socket}
    end
  end

  def handle_in(_event, _payload, socket), do: {:reply, {:error, %{reason: "invalid"}}, socket}

  defp trash_topic(workspace), do: "trash:" <> Base.url_encode64(workspace, padding: false)

  # Only resources that have stored objects can be marked.
  defp resource?(workspace, resource) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
      where: fragment("? = ANY(?)", ^resource, o.resource_ids)
    )
    |> Repo.exists?()
  end

  # Members see every trash marker, with the account that set it, so that
  # their clients restore resources whose signed metadata is not in the
  # trash (docs/sync.md, section 8.4).
  defp push_trash_state(socket) do
    {:workspace, workspace} = socket.assigns.scope
    encode = &Base.url_encode64(&1, padding: false)

    trashed =
      from(t in "trashed_resources",
        where: t.workspace == ^workspace,
        order_by: t.trashed_at,
        select: {t.resource, t.trashed_at, t.trashed_by}
      )
      |> Repo.all()
      |> Enum.map(fn {resource, since, by} ->
        %{
          resource: encode.(resource),
          since: since |> DateTime.from_naive!("Etc/UTC") |> DateTime.to_unix(:millisecond),
          by: by && encode.(by)
        }
      end)

    push(socket, "trash_state", %{trashed: trashed})
  end

  defp permitted?(workspace, account, bit) do
    with {:ok, view} when view != nil <- Scopes.view(:workspace, workspace),
         {_, _, permissions} <-
           Enum.find(Protocol.workspace_view_state(view).members, fn {member, _, _} ->
             member == account
           end) do
      Bitwise.band(permissions, Bitwise.bsl(1, bit)) != 0
    else
      _ -> false
    end
  end

  defp apply_trash("trash", workspace, resource, account) do
    Refmd.Sync.TrashedResource
    |> Ash.Changeset.for_create(:trash, %{
      workspace: workspace,
      resource: resource,
      trashed_by: account
    })
    |> Ash.create!(authorize?: false)
  end

  defp apply_trash("restore", workspace, resource, _account) do
    from(t in "trashed_resources", where: t.workspace == ^workspace and t.resource == ^resource)
    |> Repo.delete_all()
  end

  defp apply_trash("purge", workspace, resource, _account) do
    trashed? =
      from(t in "trashed_resources", where: t.workspace == ^workspace and t.resource == ^resource)
      |> Repo.exists?()

    if trashed?, do: Refmd.Sync.Retention.delete_resource(workspace, resource)
  end

  # The accounts an entry of the workspace has named, whose logs its
  # principals need to verify signers.
  defp principal?(workspace, account) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
      where:
        o.object_type == @authorization_entry and fragment("? = ANY(?)", ^account, o.account_ids),
      select: 1,
      limit: 1
    )
    |> Repo.exists?()
  end

  # The accounts that the workspace's entries name, whose logs its principals
  # need to verify signers.
  defp principals(workspace) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
      where: o.object_type == @authorization_entry,
      select: o.account_ids
    )
    |> Repo.all()
    |> List.flatten()
    |> Enum.uniq()
  end

  # Subscribes to the account logs of `accounts`, counting the records that
  # exist now; later records are pushed as they are stored.
  defp follow_accounts(socket, accounts) do
    new = Enum.reject(accounts, &Map.has_key?(socket.assigns.record_counts, &1))
    Enum.each(new, &Phoenix.PubSub.subscribe(Refmd.PubSub, "account_log:" <> &1))
    counts = Map.new(new, &{&1, record_count(&1)})
    assign(socket, :record_counts, Map.merge(socket.assigns.record_counts, counts))
  end

  defp record_count(account) do
    from(o in "objects",
      where:
        o.scope_kind == "account" and o.scope_id == ^account and o.object_type == @account_record,
      select: count()
    )
    |> Repo.one()
  end

  defp account_records(account, from) do
    from(o in "objects",
      where:
        o.scope_kind == "account" and o.scope_id == ^account and o.object_type == @account_record,
      order_by: o.position,
      offset: ^from,
      select: {o.position, o.stored_at, o.object_type, o.bytes}
    )
    |> Repo.all()
    |> Enum.map(fn {position, stored, type, bytes} ->
      {position, DateTime.to_unix(DateTime.from_naive!(stored, "Etc/UTC"), :millisecond), type,
       bytes}
    end)
  end

  @impl true
  def handle_info(:catch_up, socket), do: {:noreply, ScopeStream.catch_up(socket)}

  def handle_info(:trash_state, socket) do
    push_trash_state(socket)
    {:noreply, socket}
  end

  def handle_info({:account_updated, account}, socket) do
    case socket.assigns.record_counts do
      %{^account => count} ->
        records = account_records(account, count)

        if records != [] do
          push(socket, "account_records", {:binary, Codec.encode_batch(records, true)})
        end

        counts = Map.put(socket.assigns.record_counts, account, count + length(records))
        {:noreply, assign(socket, :record_counts, counts)}

      _ ->
        {:noreply, socket}
    end
  end

  def handle_info({:stored, entries}, socket) do
    socket =
      socket
      |> ScopeStream.stored(entries)
      |> follow_accounts(Enum.flat_map(entries, &Map.get(&1.summary, :accounts, [])))

    # A principal removed by an entry loses the channel at once.
    if Enum.any?(entries, &(&1.type == @authorization_entry)) and not still_member?(socket) do
      push(socket, "removed", %{})
      {:stop, :normal, socket}
    else
      {:noreply, socket}
    end
  end

  def handle_info(_message, socket), do: {:noreply, socket}

  defp still_member?(socket) do
    {:workspace, workspace} = socket.assigns.scope

    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil -> member?(view, socket.assigns.account)
      _ -> false
    end
  end
end
