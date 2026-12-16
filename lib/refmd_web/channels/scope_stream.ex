defmodule RefmdWeb.ScopeStream do
  @moduledoc """
  Catch-up and live delivery of a scope's objects to one channel
  (`docs/sync.md`, section 4.1).

  Catch-up reads object metadata in pages and loads and pushes the bytes of
  the visible objects 4 MiB at a time, pausing while the connection is
  backed up, so memory stays bounded however large the scope is.
  """

  import Phoenix.Channel, only: [push: 3]
  import Phoenix.Socket, only: [assign: 3]

  alias Refmd.Sync.{Codec, ObjectType, Objects, Scopes}

  require ObjectType

  # Rows of metadata read per catch-up step, and the most bytes loaded and
  # pushed at once (one larger object is pushed alone).
  @page 1000
  @batch_bytes 4 * 1024 * 1024
  # A catch-up step waits while the connection has this many messages queued,
  # so a slow client does not make the server buffer the whole scope.
  @max_queued 32

  @doc """
  Subscribes the channel to its scope and schedules the catch-up from
  `cursor`. `visible?` decides from an object's metadata whether the
  channel's principal receives it; `expand` turns a visible object into the
  objects to send, for example excerpts for guests.

  Until the catch-up completes, announcements of newly stored objects are
  dropped: each catch-up step reads the database after them, so it delivers
  those objects itself.
  """
  def start(socket, kind, id, cursor, visible?, expand \\ &default_expand/2) do
    Phoenix.PubSub.subscribe(Refmd.PubSub, Scopes.topic(kind, id))
    send(self(), :catch_up)

    socket
    |> assign(:scope, {kind, id})
    |> assign(:position, cursor)
    |> assign(:catching_up, true)
    |> assign(:visible?, visible?)
    |> assign(:expand, expand)
  end

  defp default_expand(_socket, row), do: [row]

  defp call_filter(fun, socket, row) when is_function(fun, 2), do: fun.(socket, row)
  defp call_filter(fun, _socket, row) when is_function(fun, 1), do: fun.(row)

  @doc "Runs one step of the catch-up, and schedules the next until done."
  def catch_up(socket) do
    if busy?(socket) do
      Process.send_after(self(), :catch_up, 50)
      socket
    else
      step(socket)
    end
  end

  defp busy?(%{transport_pid: pid}) when is_pid(pid) do
    case Process.info(pid, :message_queue_len) do
      {:message_queue_len, queued} -> queued > @max_queued
      nil -> false
    end
  end

  defp busy?(_socket), do: false

  defp step(socket) do
    {kind, id} = socket.assigns.scope
    rows = page(kind, id, socket.assigns.position)

    if requires_v2_upgrade?(socket, kind, rows) do
      push(socket, "upgrade_required", %{})
      assign(socket, :upgrade_required, true)
    else
      complete? = length(rows) < @page
      visible = Enum.filter(rows, fn row -> call_filter(socket.assigns.visible?, socket, row) end)

      chunks = chunk_by_size(visible)
      count = length(chunks)

      chunks
      |> Enum.with_index(1)
      |> Enum.each(fn {chunk, index} ->
        objects =
          chunk
          |> Objects.load_bytes()
          |> Enum.flat_map(fn row -> call_filter(socket.assigns.expand, socket, row) end)

        push_batch(socket, objects, complete? and index == count)
      end)

      if complete? and count == 0, do: push_batch(socket, [], true)

      position = if rows == [], do: socket.assigns.position, else: List.last(rows).position
      socket = assign(socket, :position, position)

      if complete? do
        assign(socket, :catching_up, false)
      else
        send(self(), :catch_up)
        socket
      end
    end
  end

  # Metadata of the next page of retained objects, without their bytes.
  defp page(kind, id, cursor), do: Objects.metadata_page(kind, id, cursor, @page)

  # Groups rows into chunks of at most 4 MiB of bytes.
  defp chunk_by_size(rows) do
    Enum.chunk_while(
      rows,
      {[], 0},
      fn row, {chunk, size} ->
        if chunk != [] and size + row.size > @batch_bytes,
          do: {:cont, Enum.reverse(chunk), {[row], row.size}},
          else: {:cont, {[row | chunk], size + row.size}}
      end,
      fn
        {[], _} -> {:cont, {[], 0}}
        {chunk, _} -> {:cont, Enum.reverse(chunk), {[], 0}}
      end
    )
  end

  @doc "Pushes objects that a scope server announced as stored."
  def stored(%{assigns: %{catching_up: true}} = socket, _entries), do: socket

  def stored(socket, entries) do
    fresh =
      entries
      |> Enum.filter(&(&1.position > socket.assigns.position))
      |> Enum.map(fn entry ->
        %{
          position: entry.position,
          stored_at: entry.stored_at,
          object_type: entry.type,
          bytes: entry.bytes,
          recipient_account: entry.summary.recipient_account,
          recipient_guest: entry.summary.recipient_guest,
          resource_ids: entry.summary.resources,
          resource_id: if(entry.summary.header_sequence, do: List.first(entry.summary.resources)),
          link: entry.summary.link
        }
      end)

    case fresh do
      [] ->
        socket

      _ ->
        {kind, _id} = socket.assigns.scope

        if requires_v2_upgrade?(socket, kind, fresh) do
          push(socket, "upgrade_required", %{})
          assign(socket, :upgrade_required, true)
        else
          objects =
            fresh
            |> Enum.filter(fn row -> call_filter(socket.assigns.visible?, socket, row) end)
            |> Enum.flat_map(fn row -> call_filter(socket.assigns.expand, socket, row) end)

          push_batch(socket, objects, true)
          assign(socket, :position, List.last(fresh).position)
        end
    end
  end

  defp requires_v2_upgrade?(socket, :workspace, rows) do
    if Map.get(socket.assigns, :dag_v2, true) do
      false
    else
      v2_types = ObjectType.v2_workspace_types()
      Enum.any?(rows, fn row -> row.object_type in v2_types end)
    end
  end

  defp requires_v2_upgrade?(_socket, _kind, _rows), do: false

  defp push_batch(socket, objects, caught_up?) do
    tuples = Enum.map(objects, &{&1.position, &1.stored_at, &1.object_type, &1.bytes})
    push(socket, "objects", {:binary, Codec.encode_batch(tuples, caught_up?)})
  end

  @doc """
  Submits `submission` if every object has one of the `allowed` types, and
  replies. Other submissions are refused as `forbidden` at the first object of
  another type.
  """
  def submit_allowed(socket, kind, id, submission, principal, allowed) do
    case Codec.decode_submission(submission) do
      {:ok, objects} ->
        with nil <- Enum.find_index(objects, fn {type, _bytes} -> type not in allowed end),
             :ok <- notification_budget(sender(socket, principal), id, objects) do
          reply_submission(socket, Scopes.submit(kind, id, submission, principal))
        else
          {:rate_limited, index} ->
            reply_submission(
              socket,
              {:error, %{reason: :rate_limited, index: index, sequence: nil}}
            )

          index ->
            reply_submission(socket, {:error, %{reason: :forbidden, index: index, sequence: nil}})
        end

      # The scope server reports malformed and oversized submissions.
      _ ->
        reply_submission(socket, Scopes.submit(kind, id, submission, principal))
    end
  end

  # Notifications one sender may submit to one workspace (docs/sync.md,
  # section 13): enough for mentioning every member of a large workspace
  # several times, few enough that a member or guest cannot flood the others.
  @notification_limits [{:timer.minutes(1), 200}, {:timer.hours(1), 1_000}]

  @doc """
  Counts the notifications among `objects` against the budget of `sender`
  in `workspace`. Returns `{:rate_limited, index}` with the index of the
  first notification when the budget is spent; the client submits again
  later.
  """
  def notification_budget(sender, workspace, objects) do
    notif_types = [ObjectType.notification(), ObjectType.notification_v2()]
    count = Enum.count(objects, fn {type, _bytes} -> type in notif_types end)

    if count == 0 do
      :ok
    else
      index =
        Enum.find_index(objects, fn {type, _bytes} -> type in notif_types end)

      allowed? =
        Enum.all?(@notification_limits, fn {scale, limit} ->
          key = "notifications:#{scale}:" <> Base.encode16(workspace) <> ":" <> sender

          match?({:allow, _}, Refmd.RateLimit.hit(key, scale, limit, count))
        end)

      if allowed?, do: :ok, else: {:rate_limited, index}
    end
  end

  # A member is counted by account, a guest by its certificate.
  defp sender(_socket, principal) when is_binary(principal), do: Base.encode16(principal)

  defp sender(%{assigns: %{guest: %{certificate: certificate}}}, _principal),
    do: "guest:" <> Base.encode16(:crypto.hash(:sha256, certificate))

  defp sender(_socket, _principal), do: "unknown"

  @doc "Replies to a `submit` event."
  def reply_submission(socket, result) do
    case result do
      {:ok, positions} -> {:reply, {:ok, %{positions: positions}}, socket}
      {:error, rejection} -> {:reply, {:error, rejection_body(rejection)}, socket}
    end
  end

  defp rejection_body(%{reason: reason, index: index, sequence: sequence}) do
    body = %{reason: to_string(reason), index: index}
    if sequence, do: Map.put(body, :sequence, sequence), else: body
  end

  @doc "Decodes a base64url identifier of a topic."
  def decode_id(encoded), do: Codec.decode_id(encoded)

  @doc "Whether a channel join payload advertises the `dag_v2` capability."
  def client_dag_v2?(params) do
    case Map.get(params, "capabilities") do
      list when is_list(list) -> "dag_v2" in list
      _ -> false
    end
  end

  @doc """
  Prevents v1-only clients from joining a v2 DAG workspace and corrupting their
  local cursor via lossy decoding.
  """
  def check_v2_capability(workspace, params) do
    dag_v2? = client_dag_v2?(params)

    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        if Refmd.Protocol.federated_workspace_view_state(view).is_v2 and not dag_v2? do
          {:error, :upgrade_required}
        else
          :ok
        end

      _ ->
        :ok
    end
  end

  @doc """
  Stops the channel with a `"removed"` push when `entries` include an
  authorization entry and `still_allowed?.()` returns `false`.
  """
  def check_revoked(socket, entries, still_allowed?) do
    auth_types = ObjectType.authorization_types()

    if Enum.any?(entries, &(&1.type in auth_types)) and
         not still_allowed?.() do
      push(socket, "removed", %{})
      {:stop, :normal, socket}
    else
      {:noreply, socket}
    end
  end

  @doc "Reads the `after` cursor of a join payload."
  def after_position(%{"after" => cursor}) when is_integer(cursor) and cursor >= 0, do: cursor
  def after_position(_), do: 0
end
