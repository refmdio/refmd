defmodule Refmd.Sync.Retention.Cleanup do
  @moduledoc false

  import Ecto.Query

  alias Refmd.{Protocol, Repo, Storage}
  alias Refmd.Sync.{ObjectType, Scopes, ScopeStore}

  require ObjectType

  @day_ms 24 * 60 * 60 * 1000
  @message_days 30
  @deleted_workspace_days 30

  def delete_expired_federation_records(now) do
    from(p in "removed_workspace_proofs", where: p.expires_at < ^now) |> Repo.delete_all()

    from(i in "federated_invites", where: i.expires_at < ^now and i.status == "pending")
    |> Repo.delete_all()

    from(n in "federation_s2s_nonces", where: n.expires_at < ^now) |> Repo.delete_all()

    outbox_cutoff = DateTime.add(now, -7 * @day_ms, :millisecond)
    from(o in "federation_outbox", where: o.inserted_at < ^outbox_cutoff) |> Repo.delete_all()
    :ok
  end

  def ready_for_deleted_cleanup?(_workspace, false, _now), do: true

  def ready_for_deleted_cleanup?(workspace, true, now) do
    # Enforce the 24-hour deferred grace window for v2 federated workspaces so
    # periodic retention never wipes content before a concurrent higher-tier
    # RemoveMember can arrive and reverse DeleteWorkspace.
    grace_cutoff = DateTime.add(now, -@day_ms, :millisecond)
    auth_types = ObjectType.authorization_types()

    last_auth_at =
      Repo.one(
        from(o in "objects",
          where:
            o.scope_kind == "workspace" and o.scope_id == ^workspace and
              o.object_type in ^auth_types,
          select: max(o.stored_at)
        )
      )

    case last_auth_at do
      nil -> true
      ts -> DateTime.compare(to_datetime(ts), grace_cutoff) != :gt
    end
  end

  def resources_with_snapshots(workspace) do
    snap_types = [ObjectType.snapshot(), ObjectType.snapshot_v2()]

    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
      where: o.object_type in ^snap_types and is_nil(o.deleted_at),
      distinct: true,
      select: o.resource_id
    )
    |> Repo.all()
  end

  # Deletes update batches covered by the base snapshot and older snapshots
  # whose coverage the base snapshot includes.
  def compact(view, workspace, resource, cutoff) do
    snap_types = [ObjectType.snapshot(), ObjectType.snapshot_v2()]
    update_types = [ObjectType.update_batch(), ObjectType.update_batch_v2()]

    snapshots =
      from(o in "objects",
        where:
          o.scope_kind == "workspace" and o.scope_id == ^workspace and o.resource_id == ^resource,
        where: o.object_type in ^snap_types and is_nil(o.deleted_at),
        order_by: o.position,
        select: %{id: o.id, object_type: o.object_type, bytes: o.bytes, stored_at: o.stored_at}
      )
      |> Repo.all()

    case Protocol.federated_workspace_view_base_snapshot(
           view,
           resource,
           Enum.map(snapshots, &{&1.object_type, &1.bytes})
         ) do
      nil ->
        :ok

      {index, coverage} ->
        base = Enum.at(snapshots, index)
        covered = Map.new(coverage)

        from(o in "objects",
          where:
            o.scope_kind == "workspace" and o.scope_id == ^workspace and
              o.resource_id == ^resource,
          where:
            o.object_type in ^update_types and is_nil(o.deleted_at) and
              o.stored_at < ^cutoff,
          select: {o.id, o.signer_certificate, o.header_sequence}
        )
        |> Repo.all()
        |> Enum.filter(fn {_, certificate, sequence} ->
          Map.get(covered, certificate, -1) >= sequence
        end)
        |> Enum.map(&elem(&1, 0))
        |> mark_deleted()

        snapshots
        |> Enum.reject(&(&1.id == base.id))
        |> Enum.filter(&(DateTime.compare(to_datetime(&1.stored_at), cutoff) == :lt))
        |> Enum.filter(fn snapshot ->
          cov =
            if snapshot.object_type == ObjectType.snapshot_v2(),
              do: Protocol.snapshot_coverage_v2(snapshot.bytes),
              else: Protocol.snapshot_coverage(snapshot.bytes)

          (cov || [{nil, nil}])
          |> Enum.all?(fn {certificate, last} -> Map.get(covered, certificate, -1) >= last end)
        end)
        |> Enum.map(& &1.id)
        |> mark_deleted()
    end
  end

  # Enrollment messages and notifications are deleted 30 days after they are
  # stored (docs/sync.md, section 3.2).
  def delete_messages(now) do
    cutoff = DateTime.add(now, -@message_days * @day_ms, :millisecond)

    types = [
      ObjectType.notification(),
      ObjectType.notification_v2() | ObjectType.enrollment_messages()
    ]

    from(o in "objects",
      where: o.object_type in ^types,
      where: is_nil(o.deleted_at) and o.stored_at < ^cutoff,
      select: o.id
    )
    |> Repo.all()
    |> mark_deleted()
  end

  def delete_resource(workspace, resource) do
    manifest_types = [ObjectType.attachment_manifest(), ObjectType.attachment_manifest_v2()]

    attachments =
      from(o in "objects",
        where:
          o.scope_kind == "workspace" and o.scope_id == ^workspace and o.resource_id == ^resource,
        where: o.object_type in ^manifest_types and is_nil(o.deleted_at),
        select: {o.object_type, o.bytes}
      )
      |> Repo.all()
      |> Enum.flat_map(fn {type, bytes} ->
        res =
          if type == ObjectType.attachment_manifest_v2(),
            do: Protocol.attachment_manifest_v2_check(bytes, []),
            else: Protocol.attachment_manifest_check(bytes, [])

        case res do
          {:ok, attachment, _, _, _} -> [attachment]
          _ -> []
        end
      end)

    Enum.each(attachments, &delete_chunks(workspace, &1))
    Refmd.Publishing.delete_resource(workspace, resource)

    from(o in "objects",
      where:
        o.scope_kind == "workspace" and o.scope_id == ^workspace and o.resource_id == ^resource,
      where: is_nil(o.deleted_at),
      select: o.id
    )
    |> Repo.all()
    |> mark_deleted()

    from(t in "trashed_resources", where: t.workspace == ^workspace and t.resource == ^resource)
    |> Repo.delete_all()

    :ok
  end

  def cleanup_deleted_workspace(workspace, now) do
    cleanup_workspace_dependents(workspace)

    state_types = ObjectType.workspace_state_types()

    from(o in "objects",
      where:
        o.scope_kind == "workspace" and o.scope_id == ^workspace and
          o.object_type not in ^state_types and is_nil(o.deleted_at),
      select: o.id
    )
    |> Repo.all()
    |> mark_deleted()

    from(s in "scopes",
      where: s.kind == "workspace" and s.scope_id == ^workspace and is_nil(s.deleted_at)
    )
    |> Repo.update_all(set: [deleted_at: now])

    Refmd.Sync.Quotas.recount_scope(:workspace, workspace)
    :ok
  end

  def purge_workspace(workspace) do
    cleanup_workspace_dependents(workspace)

    from(p in "workspace_federation_peers", where: p.workspace == ^workspace)
    |> Repo.delete_all()

    Refmd.Federation.State.invalidate_cached_peers(workspace)

    from(o in "objects", where: o.scope_kind == "workspace" and o.scope_id == ^workspace)
    |> Repo.delete_all()

    from(s in "scopes", where: s.kind == "workspace" and s.scope_id == ^workspace)
    |> Repo.delete_all()

    Scopes.stop(:workspace, workspace)
    :ok
  end

  def cleanup_account_scope(account) when is_binary(account) do
    referenced? =
      from(o in "objects",
        join: s in "scopes",
        on: s.kind == o.scope_kind and s.scope_id == o.scope_id,
        where:
          o.scope_kind == "workspace" and
            o.object_type in ^ObjectType.authorization_types() and
            is_nil(s.deleted_at) and
            fragment("? @> ?", o.account_ids, type(^[account], {:array, :binary})),
        limit: 1,
        select: 1
      )
      |> Repo.exists?()

    if referenced? do
      Scopes.stop(:account, account)

      from(o in "objects",
        where:
          o.scope_kind == "account" and o.scope_id == ^account and
            o.object_type != ^ObjectType.account_record()
      )
      |> Repo.delete_all()

      ScopeStore.delete_checkpoint(:account, account)
      Refmd.Sync.Quotas.recount_scope(:account, account)
    else
      from(o in "objects", where: o.scope_kind == "account" and o.scope_id == ^account)
      |> Repo.delete_all()

      from(s in "scopes", where: s.kind == "account" and s.scope_id == ^account)
      |> Repo.delete_all()

      Scopes.stop(:account, account)
    end

    :ok
  end

  def delete_expired_deleted_workspaces(now) do
    cutoff = DateTime.add(now, -@deleted_workspace_days * @day_ms, :millisecond)

    from(s in "scopes",
      where: s.kind == "workspace" and not is_nil(s.deleted_at) and s.deleted_at < ^cutoff,
      select: s.scope_id
    )
    |> Repo.all()
    |> Enum.each(&purge_workspace/1)
  end

  def delete_unreferenced_chunks(now) do
    cutoff = DateTime.add(now, -@day_ms, :millisecond)

    from(c in "attachment_chunks",
      where: is_nil(c.manifest_position) and c.uploaded_at < ^cutoff,
      distinct: true,
      select: {c.workspace, c.attachment}
    )
    |> Repo.all()
    |> Enum.each(fn {workspace, attachment} -> delete_chunks(workspace, attachment) end)
  end

  defp to_datetime(%DateTime{} = value), do: value
  defp to_datetime(%NaiveDateTime{} = value), do: DateTime.from_naive!(value, "Etc/UTC")

  defp mark_deleted([]), do: :ok

  defp mark_deleted(ids) do
    from(o in "objects", where: o.id in ^ids)
    |> Repo.update_all(set: [bytes: <<>>, deleted_at: DateTime.utc_now()])

    :ok
  end

  defp cleanup_workspace_dependents(workspace) do
    delete_workspace_chunks(workspace)
    Refmd.Publishing.delete_workspace(workspace)
    Refmd.Accounts.Invitations.delete_workspace(workspace)

    from(g in "guests", where: g.workspace == ^workspace) |> Repo.delete_all()
    from(t in "trashed_resources", where: t.workspace == ^workspace) |> Repo.delete_all()
  end

  defp delete_workspace_chunks(workspace) do
    chunks =
      from(c in "attachment_chunks",
        where: c.workspace == ^workspace,
        select: {c.id, c.attachment, c.index}
      )
      |> Repo.all()

    Enum.each(chunks, fn {_, attachment, index} ->
      Storage.delete(Storage.chunk_key(workspace, attachment, index))
    end)

    from(c in "attachment_chunks", where: c.workspace == ^workspace)
    |> Repo.delete_all()
  end

  defp delete_chunks(workspace, attachment) do
    chunks =
      from(c in "attachment_chunks",
        where: c.workspace == ^workspace and c.attachment == ^attachment,
        select: {c.id, c.index}
      )
      |> Repo.all()

    Enum.each(chunks, fn {_, index} ->
      Storage.delete(Storage.chunk_key(workspace, attachment, index))
    end)

    from(c in "attachment_chunks", where: c.id in ^Enum.map(chunks, &elem(&1, 0)))
    |> Repo.delete_all()
  end
end
