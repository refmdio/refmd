defmodule Refmd.Sync.Objects do
  @moduledoc """
  Read queries over the `objects` table shared by sync streams, channels, and
  controllers.
  """

  import Ecto.Query

  alias Refmd.Repo
  alias Refmd.Sync.{Codec, ObjectType}

  require ObjectType

  @doc "Whether any object has been stored in `scope_kind` / `scope_id`."
  def exists?(scope_kind, scope_id) do
    from(o in "objects",
      where: o.scope_kind == ^to_string(scope_kind) and o.scope_id == ^scope_id,
      select: 1,
      limit: 1
    )
    |> Repo.exists?()
  end

  @doc "Whether `workspace` holds any stored object referencing `resource`."
  def resource_exists?(workspace, resource) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
      where: fragment("? = ANY(?)", ^resource, o.resource_ids)
    )
    |> Repo.exists?()
  end

  @doc "Encodes an account's stored account-record log as a complete `ObjectBatch`."
  def account_log_batch(account) do
    from(o in "objects",
      where:
        o.scope_kind == "account" and o.scope_id == ^account and
          o.object_type == ^ObjectType.account_record(),
      order_by: o.position,
      select: {o.position, o.stored_at, o.object_type, o.bytes}
    )
    |> Repo.all()
    |> Enum.map(fn {position, stored, type, bytes} ->
      {position, DateTime.to_unix(DateTime.from_naive!(stored, "Etc/UTC"), :millisecond), type,
       bytes}
    end)
    |> Codec.encode_batch(true)
  end

  @doc "Reads one page of retained object metadata after `cursor`, without bytes."
  def metadata_page(kind, id, cursor, page_size) do
    from(o in "objects",
      where: o.scope_kind == ^to_string(kind) and o.scope_id == ^id,
      where: o.position > ^cursor and is_nil(o.deleted_at),
      order_by: o.position,
      limit: ^page_size,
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

  @doc "Loads the `bytes` column for the given metadata rows, preserving order."
  def load_bytes([]), do: []

  def load_bytes(rows) do
    ids = Enum.map(rows, & &1.id)

    bytes_by_id =
      from(o in "objects", where: o.id in ^ids, select: {o.id, o.bytes})
      |> Repo.all()
      |> Map.new()

    Enum.map(rows, &Map.put(&1, :bytes, Map.fetch!(bytes_by_id, &1.id)))
  end
end
