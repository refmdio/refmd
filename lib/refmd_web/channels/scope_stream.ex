defmodule RefmdWeb.ScopeStream do
  @moduledoc """
  Catch-up and live delivery of a scope's objects to one channel
  (`docs/sync.md`, section 4.1).

  The channel subscribes to the scope before catching up, so that objects
  stored meanwhile wait in its mailbox; objects at or before the position
  already pushed are skipped.
  """

  import Ecto.Query
  import Phoenix.Channel, only: [push: 3]
  import Phoenix.Socket, only: [assign: 3]

  alias Refmd.Repo
  alias Refmd.Sync.{Codec, Scopes}

  @page 256
  @batch_bytes 4 * 1024 * 1024

  @doc """
  Subscribes the channel to its scope and schedules the catch-up from
  `cursor`. `visible?` decides which objects the channel's principal receives.
  """
  def start(socket, kind, id, cursor, visible?, expand \\ &List.wrap/1) do
    Phoenix.PubSub.subscribe(Refmd.PubSub, Scopes.topic(kind, id))
    send(self(), :catch_up)

    socket
    |> assign(:scope, {kind, id})
    |> assign(:position, cursor)
    |> assign(:visible?, visible?)
    |> assign(:expand, expand)
  end

  # The objects a channel's principal receives for stored objects: the
  # visible ones, each expanded, for example into excerpts for guests.
  defp deliverable(socket, rows) do
    rows
    |> Enum.filter(fn row -> socket.assigns.visible?.(row) end)
    |> Enum.flat_map(fn row -> socket.assigns.expand.(row) end)
  end

  @doc "Pushes every stored object after the channel's position."
  def catch_up(socket) do
    {kind, id} = socket.assigns.scope
    catch_up(socket, kind, id)
  end

  defp catch_up(socket, kind, id) do
    rows = page(kind, id, socket.assigns.position)
    visible = deliverable(socket, rows)
    complete? = length(rows) < @page
    push_batches(socket, visible, complete?)

    position =
      rows |> List.last() |> then(&if(&1, do: &1.position, else: socket.assigns.position))

    socket = assign(socket, :position, position)
    if complete?, do: socket, else: catch_up(socket, kind, id)
  end

  defp page(kind, id, cursor) do
    from(o in "objects",
      where: o.scope_kind == ^to_string(kind) and o.scope_id == ^id,
      where: o.position > ^cursor and is_nil(o.deleted_at),
      order_by: o.position,
      limit: @page,
      select: %{
        position: o.position,
        stored_at: o.stored_at,
        object_type: o.object_type,
        bytes: o.bytes,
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

  @doc "Pushes objects that a scope server announced as stored."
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
        push_batches(socket, deliverable(socket, fresh), true)
        assign(socket, :position, List.last(fresh).position)
    end
  end

  # Splits objects into batches of at most 4 MiB, unless one object is larger.
  defp push_batches(socket, objects, caught_up?) do
    objects
    |> Enum.chunk_while(
      {[], 0},
      fn object, {batch, size} ->
        bytes = byte_size(object.bytes) + 32

        if batch != [] and size + bytes > @batch_bytes do
          {:cont, Enum.reverse(batch), {[object], bytes}}
        else
          {:cont, {[object | batch], size + bytes}}
        end
      end,
      fn
        {[], _} -> {:cont, {[], 0}}
        {batch, _} -> {:cont, Enum.reverse(batch), {[], 0}}
      end
    )
    |> then(fn batches -> if batches == [] and caught_up?, do: [[]], else: batches end)
    |> Enum.with_index(1)
    |> then(fn indexed -> Enum.map(indexed, &{&1, length(indexed)}) end)
    |> Enum.each(fn {{batch, index}, count} ->
      tuples = Enum.map(batch, &{&1.position, &1.stored_at, &1.object_type, &1.bytes})

      push(
        socket,
        "objects",
        {:binary, Codec.encode_batch(tuples, caught_up? and index == count)}
      )
    end)
  end

  @doc """
  Submits `submission` if every object has one of the `allowed` types, and
  replies. Other submissions are refused as `forbidden` at the first object of
  another type.
  """
  def submit_allowed(socket, kind, id, submission, principal, allowed) do
    case Codec.decode_submission(submission) do
      {:ok, objects} ->
        case Enum.find_index(objects, fn {type, _bytes} -> type not in allowed end) do
          nil ->
            reply_submission(socket, Scopes.submit(kind, id, submission, principal))

          index ->
            reply_submission(socket, {:error, %{reason: :forbidden, index: index, sequence: nil}})
        end

      # The scope server reports malformed and oversized submissions.
      _ ->
        reply_submission(socket, Scopes.submit(kind, id, submission, principal))
    end
  end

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
