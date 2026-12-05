defmodule RefmdWeb.ScopeStream do
  @moduledoc """
  Catch-up and live delivery of a scope's objects to one channel
  (`docs/sync.md`, section 4.1).

  Catch-up reads object metadata in pages and loads and pushes the bytes of
  the visible objects 4 MiB at a time, pausing while the connection is
  backed up, so memory stays bounded however large the scope is.
  """

  import Ecto.Query
  import Phoenix.Channel, only: [push: 3]
  import Phoenix.Socket, only: [assign: 3]

  alias Refmd.Repo
  alias Refmd.Sync.{Codec, Scopes}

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
  def start(socket, kind, id, cursor, visible?, expand \\ &List.wrap/1) do
    Phoenix.PubSub.subscribe(Refmd.PubSub, Scopes.topic(kind, id))
    send(self(), :catch_up)

    socket
    |> assign(:scope, {kind, id})
    |> assign(:position, cursor)
    |> assign(:catching_up, true)
    |> assign(:visible?, visible?)
    |> assign(:expand, expand)
  end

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
    complete? = length(rows) < @page
    visible = Enum.filter(rows, fn row -> socket.assigns.visible?.(row) end)

    chunks = chunk_by_size(visible)
    count = length(chunks)

    chunks
    |> Enum.with_index(1)
    |> Enum.each(fn {chunk, index} ->
      objects = chunk |> load_bytes() |> Enum.flat_map(fn row -> socket.assigns.expand.(row) end)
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

  # Metadata of the next page of retained objects, without their bytes.
  defp page(kind, id, cursor) do
    from(o in "objects",
      where: o.scope_kind == ^to_string(kind) and o.scope_id == ^id,
      where: o.position > ^cursor and is_nil(o.deleted_at),
      order_by: o.position,
      limit: @page,
      select: %{
        id: o.id,
        size: fragment("octet_length(?)", o.bytes),
        position: o.position,
        stored_at: o.stored_at,
        object_type: o.object_type,
        recipient_account: o.recipient_account,
        recipient_guest: o.recipient_guest,
        resource_ids: o.resource_ids,
        resource_id: o.resource_id,
        link: o.link
      }
    )
    |> Repo.all()
    |> Enum.map(fn row ->
      %{
        row
        | stored_at:
            DateTime.to_unix(DateTime.from_naive!(row.stored_at, "Etc/UTC"), :millisecond)
      }
    end)
  end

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

  defp load_bytes(rows) do
    ids = Enum.map(rows, & &1.id)

    bytes =
      from(o in "objects", where: o.id in ^ids, select: {o.id, o.bytes})
      |> Repo.all()
      |> Map.new()

    Enum.map(rows, &Map.put(&1, :bytes, Map.fetch!(bytes, &1.id)))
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
        objects =
          fresh
          |> Enum.filter(fn row -> socket.assigns.visible?.(row) end)
          |> Enum.flat_map(fn row -> socket.assigns.expand.(row) end)

        push_batch(socket, objects, true)
        assign(socket, :position, List.last(fresh).position)
    end
  end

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

  @notification 30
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
    count = Enum.count(objects, fn {type, _bytes} -> type == @notification end)

    if count == 0 do
      :ok
    else
      index = Enum.find_index(objects, fn {type, _bytes} -> type == @notification end)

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
  def decode_id(encoded) do
    case Base.url_decode64(encoded, padding: false) do
      {:ok, <<_::128>> = id} -> {:ok, id}
      _ -> :error
    end
  end

  @doc "Reads the `after` cursor of a join payload."
  def after_position(%{"after" => cursor}) when is_integer(cursor) and cursor >= 0, do: cursor
  def after_position(_), do: 0
end
