defmodule Refmd.Sync.ScopeStore do
  @moduledoc """
  Database persistence, advisory locking, duplicate-header checks, and
  attachment manifest checks used by `Refmd.Sync.ScopeServer`.
  """

  import Ecto.Query

  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.{Attachments, Codec, ObjectType}

  require ObjectType

  @doc "Returns existing object positions when every digest in `objects` is already stored."
  def existing_positions(state, objects) do
    digests = Enum.map(objects, &Codec.digest/1)

    found =
      from(o in "objects",
        where: o.scope_kind == ^to_string(state.kind) and o.scope_id == ^state.id,
        where: o.digest in ^digests,
        select: {o.digest, o.position}
      )
      |> Repo.all()
      |> Map.new()

    if map_size(found) == length(digests) and digests != [] do
      {:existing, Enum.map(digests, &Map.fetch!(found, &1))}
    else
      :not_found
    end
  end

  @doc "Filters `account_ids` to those with a non-empty account scope in the database."
  def existing_account_scopes([]), do: []

  def existing_account_scopes(account_ids) do
    from(s in "scopes",
      where: s.kind == "account" and s.scope_id in ^account_ids and s.last_position > 0,
      select: s.scope_id
    )
    |> Repo.all()
  end

  @doc "Takes a PostgreSQL transaction-scoped advisory lock for `{state.kind, state.id}`."
  def lock(state) do
    key = "#{state.kind}:#{Base.encode16(state.id)}"
    Repo.query!("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))", [key])
  end

  @doc "Ensures the scope row exists and returns its current `last_position` inside a transaction."
  def last_position(state) do
    Repo.query!(
      """
      INSERT INTO scopes (kind, scope_id, last_position) VALUES ($1, $2, 0)
      ON CONFLICT (kind, scope_id) DO UPDATE SET kind = EXCLUDED.kind
      RETURNING last_position
      """,
      [to_string(state.kind), state.id]
    ).rows
    |> hd()
    |> hd()
  end

  @doc "Reads the current `last_position` of a scope, or `0` if not yet created."
  def current_position(state) do
    from(s in "scopes",
      where: s.kind == ^to_string(state.kind) and s.scope_id == ^state.id,
      select: s.last_position
    )
    |> Repo.one()
    |> Kernel.||(0)
  end

  @doc "Checks whether any submitted content header conflicts with a stored header digest."
  def duplicate_index(state, objects, admitted) do
    headers =
      for {{object, summary}, index} <- Enum.with_index(Enum.zip(objects, admitted)),
          summary.header_sequence != nil do
        {index, List.first(summary.resources), summary.signer_certificate,
         summary.header_sequence, Codec.digest(object)}
      end

    if headers == [] do
      nil
    else
      resources = Enum.map(headers, &elem(&1, 1))
      signers = Enum.map(headers, &elem(&1, 2))
      sequences = Enum.map(headers, &elem(&1, 3))

      stored =
        from(o in "objects",
          where: o.scope_kind == ^to_string(state.kind) and o.scope_id == ^state.id,
          where:
            fragment(
              "(?, ?, ?) IN (SELECT * FROM unnest(?::bytea[], ?::bytea[], ?::bigint[]))",
              o.resource_id,
              o.signer_certificate,
              o.header_sequence,
              type(^resources, {:array, :binary}),
              type(^signers, {:array, :binary}),
              type(^sequences, {:array, :integer})
            ),
          select: {o.resource_id, o.signer_certificate, o.header_sequence, o.digest}
        )
        |> Repo.all()
        |> Map.new(fn {resource, signer, sequence, digest} ->
          {{resource, signer, sequence}, digest}
        end)

      Enum.reduce_while(headers, stored, fn {index, resource, signer, sequence, digest}, seen ->
        key = {resource, signer, sequence}

        case Map.fetch(seen, key) do
          {:ok, ^digest} -> {:cont, seen}
          {:ok, _other} -> {:halt, {:duplicate, index}}
          :error -> {:cont, Map.put(seen, key, digest)}
        end
      end)
      |> case do
        {:duplicate, index} -> index
        _seen -> nil
      end
    end
  end

  @doc "Persists admitted objects and advances the scope's `last_position` and `bytes` counter."
  def insert(state, objects, admitted, last, added, creator, origin_server) do
    now = DateTime.utc_now()

    rows =
      objects
      |> Enum.zip(admitted)
      |> Enum.with_index(1)
      |> Enum.map(fn {{{type, bytes} = object, summary}, offset} ->
        %{
          scope_kind: to_string(state.kind),
          scope_id: state.id,
          position: last + offset,
          object_type: type,
          bytes: bytes,
          digest: Codec.digest(object),
          stored_at: now,
          resource_ids: summary.resources,
          resource_id: if(summary.header_sequence, do: List.first(summary.resources)),
          signer_certificate: summary.signer_certificate,
          header_sequence: summary.header_sequence,
          recipient_account: summary.recipient_account,
          recipient_guest: summary.recipient_guest,
          link: summary.link,
          account_ids: summary.accounts,
          entry_hash: Map.get(summary, :entry_hash),
          origin_server: origin_server
        }
      end)

    Repo.insert_all("objects", rows)

    from(s in "scopes",
      where: s.kind == ^to_string(state.kind) and s.scope_id == ^state.id,
      update: [
        set: [last_position: ^(last + length(objects)), creator: coalesce(s.creator, ^creator)],
        inc: [bytes: ^added]
      ]
    )
    |> Repo.update_all([])

    Enum.map(rows, & &1.position)
  end

  @doc "Loads stored objects after `state.position` matching `types` in position order."
  def stored(state, types) do
    from(o in "objects",
      where: o.scope_kind == ^to_string(state.kind) and o.scope_id == ^state.id,
      where: o.position > ^state.position and o.object_type in ^types,
      order_by: o.position,
      select: {o.position, o.object_type, o.bytes}
    )
    |> Repo.all()
  end

  @doc "All account IDs referenced by authorization entries in `workspace` after `after_position`."
  def workspace_account_ids(workspace, after_position \\ 0) do
    auth_types = ObjectType.authorization_types()

    base =
      from(o in "objects",
        where:
          o.scope_kind == "workspace" and o.scope_id == ^workspace and
            o.object_type in ^auth_types,
        select: o.account_ids
      )

    query =
      if is_integer(after_position) and after_position > 0 do
        from(o in base, where: o.position > ^after_position)
      else
        base
      end

    query
    |> Repo.all()
    |> List.flatten()
    |> MapSet.new()
  end

  @doc "Loads the persisted binary view checkpoint for `{kind, id}`, or `nil`."
  def load_checkpoint(kind, id) do
    from(c in "scope_checkpoints",
      where: c.scope_kind == ^to_string(kind) and c.scope_id == ^id,
      select: %{
        position: c.position,
        format_version: c.format_version,
        account_ids: c.account_ids,
        bytes: c.bytes
      }
    )
    |> Repo.one()
  end

  @doc """
  Upserts a binary view checkpoint for `{kind, id}` at `position`, guarded so a
  stale checkpoint never overwrites if the scope row was deleted, truncated
  below `position`, or already holds a newer valid checkpoint.
  """
  def put_checkpoint(kind, id, position, account_ids, bytes)
      when is_integer(position) and position > 0 and is_list(account_ids) and is_binary(bytes) do
    version = Protocol.checkpoint_format_version()

    Repo.query!(
      """
      INSERT INTO scope_checkpoints (
        scope_kind, scope_id, position, format_version, account_ids, bytes, updated_at
      )
      SELECT $1, $2, $3, $4, $5::bytea[], $6, (NOW() AT TIME ZONE 'utc')
      FROM scopes AS s
      WHERE s.kind = $1 AND s.scope_id = $2 AND s.last_position >= $3
      ON CONFLICT (scope_kind, scope_id) DO UPDATE SET
        position = EXCLUDED.position,
        format_version = EXCLUDED.format_version,
        account_ids = EXCLUDED.account_ids,
        bytes = EXCLUDED.bytes,
        updated_at = EXCLUDED.updated_at
      WHERE scope_checkpoints.position <= EXCLUDED.position
         OR scope_checkpoints.format_version <> EXCLUDED.format_version
         OR scope_checkpoints.position > (
              SELECT s2.last_position FROM scopes AS s2
              WHERE s2.kind = EXCLUDED.scope_kind AND s2.scope_id = EXCLUDED.scope_id
            )
      """,
      [to_string(kind), id, position, version, account_ids, bytes]
    )

    :ok
  end

  @doc """
  Advances an existing checkpoint's `position` in place without re-writing
  `bytes` when only non-state-mutating content objects advanced `last_position`.
  Requires `c.position >= min_position` so an externally rewound checkpoint row
  is never advanced past un-applied state mutations. Returns `:ok` if updated,
  or `:missing` if no eligible checkpoint row exists.
  """
  def advance_checkpoint_position(kind, id, position, min_position \\ 1)
      when is_integer(position) and position > 0 and is_integer(min_position) and min_position > 0 do
    version = Protocol.checkpoint_format_version()

    result =
      Repo.query!(
        """
        UPDATE scope_checkpoints AS c
        SET position = $3, updated_at = (NOW() AT TIME ZONE 'utc')
        FROM scopes AS s
        WHERE c.scope_kind = $1 AND c.scope_id = $2
          AND s.kind = $1 AND s.scope_id = $2
          AND s.last_position >= $3
          AND c.format_version = $4
          AND c.position <= $3
          AND c.position >= $5
        """,
        [to_string(kind), id, position, version, min_position]
      )

    if result.num_rows > 0, do: :ok, else: :missing
  end

  @doc "Deletes the stored checkpoint row for `{kind, id}`, if any."
  def delete_checkpoint(kind, id) do
    from(c in "scope_checkpoints",
      where: c.scope_kind == ^to_string(kind) and c.scope_id == ^id
    )
    |> Repo.delete_all()

    :ok
  end

  @doc "Verifies attachment manifest chunk presence (local) or chunk-count bounds (federated)."
  def attachments_present(%{kind: :workspace, id: workspace}, objects, nil) do
    objects
    |> Enum.with_index()
    |> Enum.find_value(:ok, fn
      {{ObjectType.attachment_manifest(), bytes}, index} ->
        case Attachments.check_manifest(workspace, bytes) do
          :ok -> nil
          :too_large -> {:error, %{reason: :too_large, index: index, sequence: nil}}
          :pending -> {:error, %{reason: :pending, index: index, sequence: nil}}
        end

      {{ObjectType.attachment_manifest_v2(), bytes}, index} ->
        case Attachments.check_manifest_v2(workspace, bytes) do
          :ok -> nil
          :too_large -> {:error, %{reason: :too_large, index: index, sequence: nil}}
          :pending -> {:error, %{reason: :pending, index: index, sequence: nil}}
        end

      _ ->
        nil
    end)
  end

  def attachments_present(%{kind: :workspace}, objects, origin_server)
      when is_binary(origin_server) do
    objects
    |> Enum.with_index()
    |> Enum.find_value(:ok, fn
      {{ObjectType.attachment_manifest(), bytes}, index} ->
        if Attachments.check_manifest_bounds(bytes) == :too_large,
          do: {:error, %{reason: :too_large, index: index, sequence: nil}}

      {{ObjectType.attachment_manifest_v2(), bytes}, index} ->
        if Attachments.check_manifest_v2_bounds(bytes) == :too_large,
          do: {:error, %{reason: :too_large, index: index, sequence: nil}}

      _ ->
        nil
    end)
  end

  def attachments_present(_state, _objects, _origin_server), do: :ok

  @doc "Marks uploaded attachment chunks as referenced once their manifest is stored."
  def mark_attachments(%{kind: :workspace, id: workspace}, objects, positions) do
    for {{type, bytes}, position} <- Enum.zip(objects, positions),
        type in [ObjectType.attachment_manifest(), ObjectType.attachment_manifest_v2()] do
      check =
        if type == ObjectType.attachment_manifest_v2(),
          do: Protocol.attachment_manifest_v2_check(bytes, []),
          else: Protocol.attachment_manifest_check(bytes, [])

      case check do
        {:ok, attachment, _, _, _} ->
          Attachments.mark_referenced(workspace, attachment, position)

        _ ->
          :ok
      end
    end

    :ok
  end

  def mark_attachments(_state, _objects, _positions), do: :ok
end
