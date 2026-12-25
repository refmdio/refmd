defmodule Refmd.Sync.Objects do
  @moduledoc """
  Read queries over the `objects` table shared by sync streams, channels, and
  controllers.
  """

  import Ecto.Query

  alias Refmd.Repo
  alias Refmd.Sync.{Codec, ObjectType}

  require ObjectType

  @doc """
  Applies one stored workspace state object (`type`, `bytes`) onto `view` (or
  initializes `view` from its v1 or v2 creation authorization entry with
  `account_views`).
  """
  def apply_workspace_object(nil, type, bytes, account_views)
      when type in [ObjectType.authorization_entry(), ObjectType.authorization_entry_v2()] do
    Refmd.Protocol.federated_workspace_view_create(
      Codec.encode_object({type, bytes}),
      account_views
    )
  end

  def apply_workspace_object(nil, _type, _bytes, _account_views), do: {:error, :missing_creation}

  def apply_workspace_object(view, type, bytes, _account_views) do
    case Refmd.Protocol.federated_workspace_view_apply(
           view,
           Codec.encode_submission([{type, bytes}])
         ) do
      {:ok, _} -> {:ok, view}
      error -> error
    end
  end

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
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace and is_nil(o.deleted_at),
      where: fragment("? @> ?", o.resource_ids, type(^[resource], {:array, :binary})),
      select: 1,
      limit: 1
    )
    |> Repo.exists?()
  end

  @doc "Converts a database timestamp to Unix milliseconds."
  def to_unix_ms(%NaiveDateTime{} = stored),
    do: DateTime.to_unix(DateTime.from_naive!(stored, "Etc/UTC"), :millisecond)

  def to_unix_ms(%DateTime{} = stored), do: DateTime.to_unix(stored, :millisecond)
  def to_unix_ms(stored) when is_integer(stored), do: stored

  @doc "Whether any authorization entry (v1 or v2) of `workspace` names `account`."
  def workspace_principal?(workspace, account) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
      where:
        o.object_type in [16, 32] and
          fragment("? @> ?", o.account_ids, type(^[account], {:array, :binary})),
      select: 1,
      limit: 1
    )
    |> Repo.exists?()
  end

  @doc "The distinct accounts named by authorization entries (v1 or v2) of `workspace`."
  def workspace_principals(workspace) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
      where: o.object_type in [16, 32],
      select: o.account_ids
    )
    |> Repo.all()
    |> List.flatten()
    |> Enum.uniq()
  end

  @doc "The count of stored account records for `account`."
  def account_record_count(account) do
    from(o in "objects",
      where:
        o.scope_kind == "account" and o.scope_id == ^account and
          o.object_type == ^ObjectType.account_record(),
      select: count()
    )
    |> Repo.one()
  end

  @doc "Stored account records for `account` from sequence offset `from`."
  def account_records(account, from \\ 0) do
    from(o in "objects",
      where:
        o.scope_kind == "account" and o.scope_id == ^account and
          o.object_type == ^ObjectType.account_record(),
      order_by: o.position,
      offset: ^from,
      select: {o.position, o.stored_at, o.object_type, o.bytes}
    )
    |> Repo.all()
    |> Enum.map(fn {position, stored, type, bytes} ->
      {position, to_unix_ms(stored), type, bytes}
    end)
  end

  @doc "Encodes an account's stored account-record log as a complete `ObjectBatch`."
  def account_log_batch(account) do
    account
    |> account_records()
    |> Codec.encode_batch(true)
  end

  @doc """
  Reads up to `page_size` retained objects of `resource` in `workspace` visible
  to `account` after `cursor`, bounded to `max_bytes`, and returns
  `{objects, complete?}`.
  """
  def resource_page(
        workspace,
        account,
        resource,
        cursor,
        page_size \\ 1000,
        max_bytes \\ 4 * 1024 * 1024
      ) do
    rows =
      from(o in "objects",
        where: o.scope_kind == "workspace" and o.scope_id == ^workspace and is_nil(o.deleted_at),
        where:
          o.position > ^cursor and
            fragment("? @> ?", o.resource_ids, type(^[resource], {:array, :binary})),
        where:
          is_nil(o.recipient_guest) and
            (is_nil(o.recipient_account) or o.recipient_account == ^account),
        order_by: o.position,
        limit: ^page_size,
        select: {o.id, o.position, fragment("octet_length(?)", o.bytes)}
      )
      |> Repo.all()

    {chosen, _} =
      Enum.reduce_while(rows, {[], 0}, fn {id, _position, size}, {chosen, total} ->
        if chosen != [] and total + size > max_bytes,
          do: {:halt, {chosen, total}},
          else: {:cont, {[id | chosen], total + size}}
      end)

    objects =
      if chosen == [] do
        []
      else
        from(o in "objects",
          where: o.id in ^chosen,
          order_by: o.position,
          select: {o.position, o.stored_at, o.object_type, o.bytes}
        )
        |> Repo.all()
        |> Enum.map(fn {position, stored, type, bytes} ->
          {position, to_unix_ms(stored), type, bytes}
        end)
      end

    complete? = length(chosen) == length(rows) and length(rows) < page_size
    {objects, complete?}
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
    |> Enum.map(fn row -> %{row | stored_at: to_unix_ms(row.stored_at)} end)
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

  @doc "Distinct workspace IDs whose authorization entries reference `account`."
  @spec account_workspaces(binary()) :: [binary()]
  def account_workspaces(<<_::128>> = account) do
    from(o in "objects",
      where:
        o.scope_kind == "workspace" and
          o.object_type in [16, 32] and
          fragment("? @> ?", o.account_ids, type(^[account], {:array, :binary})),
      distinct: true,
      select: o.scope_id
    )
    |> Repo.all()
  end

  @doc "All authorization entries of `workspace` in position order, with account IDs."
  def workspace_auth_entries(<<_::128>> = workspace) do
    from(o in "objects",
      where:
        o.scope_kind == "workspace" and o.scope_id == ^workspace and
          o.object_type in ^ObjectType.authorization_types(),
      order_by: o.position,
      select: {o.position, o.stored_at, o.object_type, o.bytes, o.account_ids}
    )
    |> Repo.all()
  end

  @doc "Whether `entry_hash` is already stored in `workspace`."
  def entry_hash_exists?(<<_::128>> = workspace, entry_hash) when is_binary(entry_hash) do
    from(o in "objects",
      where:
        o.scope_kind == "workspace" and o.scope_id == ^workspace and
          o.entry_hash == ^entry_hash,
      select: 1,
      limit: 1
    )
    |> Repo.exists?()
  end

  @doc """
  Loads non-deleted authorization and content rows for `workspace` state export,
  returning `{auth_rows, content_rows}` each bounded to `limit + 1` rows so the
  caller can detect truncation.
  """
  def workspace_export_rows(<<_::128>> = workspace, limit) do
    auth_types = ObjectType.authorization_types()

    auth_rows =
      from(o in "objects",
        where:
          o.scope_kind == "workspace" and o.scope_id == ^workspace and
            o.object_type in ^auth_types and is_nil(o.deleted_at),
        order_by: o.position,
        limit: ^(limit + 1),
        select: {o.position, o.object_type, o.bytes}
      )
      |> Repo.all()

    content_rows =
      from(o in "objects",
        where:
          o.scope_kind == "workspace" and o.scope_id == ^workspace and
            o.object_type not in ^auth_types and is_nil(o.deleted_at),
        order_by: o.position,
        limit: ^(limit + 1),
        select: {o.position, o.object_type, o.bytes}
      )
      |> Repo.all()

    {auth_rows, content_rows}
  end

  @doc """
  Looks up non-deleted workspace objects matching `hashes` (including legacy v1
  authorization entries whose `entry_hash` column is `NULL`).
  """
  def workspace_entries_by_hashes(<<_::128>> = workspace, hashes) when is_list(hashes) do
    by_hash =
      from(o in "objects",
        where:
          o.scope_kind == "workspace" and o.scope_id == ^workspace and
            o.entry_hash in ^hashes and is_nil(o.deleted_at),
        select: {o.entry_hash, o.object_type, o.bytes, o.account_ids}
      )
      |> Repo.all()
      |> Map.new(fn {h, type, bytes, accts} -> {h, {type, bytes, accts}} end)

    if map_size(by_hash) < length(hashes) do
      v1_rows =
        from(o in "objects",
          where:
            o.scope_kind == "workspace" and o.scope_id == ^workspace and
              o.object_type == ^ObjectType.authorization_entry() and
              is_nil(o.entry_hash) and is_nil(o.deleted_at),
          select: {o.object_type, o.bytes, o.account_ids}
        )
        |> Repo.all()

      Enum.reduce(v1_rows, by_hash, fn {type, bytes, accts}, acc ->
        case Refmd.Protocol.authorization_entry_v1_info(bytes) do
          {:ok, %{entry_hash: h}} -> Map.put_new(acc, h, {type, bytes, accts})
          _ -> acc
        end
      end)
    else
      by_hash
    end
  end

  @doc "Non-deleted attachment manifest objects for `workspace`, newest first."
  def workspace_manifest_objects(<<_::128>> = workspace) do
    manifest_types = [ObjectType.attachment_manifest(), ObjectType.attachment_manifest_v2()]

    from(o in "objects",
      where:
        o.scope_kind == "workspace" and o.scope_id == ^workspace and
          o.object_type in ^manifest_types and is_nil(o.deleted_at),
      order_by: [desc: o.position],
      select: {o.position, o.object_type, o.bytes, o.origin_server}
    )
    |> Repo.all()
  end
end
