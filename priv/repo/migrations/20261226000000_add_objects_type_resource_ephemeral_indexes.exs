defmodule Refmd.Repo.Migrations.AddObjectsTypeResourceEphemeralIndexes do
  @moduledoc """
  Adds concurrent indexes on `objects` to eliminate `O(N_history)` workspace
  and cluster-wide scans for type-filtered lookups (`workspace_principals`,
  `ScopeStore.stored`, `Removal.replay`), resource-scoped queries
  (`resource_page`, `resource_exists?`, `covering_links`), share-link lookups
  (`covered_resources`), and 30-day ephemeral message retention cleanup.
  """

  use Ecto.Migration

  @disable_ddl_transaction true
  @disable_migration_lock true

  def up do
    create_if_not_exists index(
                           :objects,
                           [:scope_kind, :scope_id, :object_type, :position],
                           name: :objects_scope_type_position_index,
                           concurrently: true
                         )

    create_if_not_exists index(
                           :objects,
                           [:resource_ids],
                           name: :objects_workspace_resource_ids_gin_index,
                           using: :gin,
                           where: "scope_kind = 'workspace' AND deleted_at IS NULL",
                           concurrently: true
                         )

    create_if_not_exists index(
                           :objects,
                           [:scope_kind, :scope_id, :link, :position],
                           name: :objects_workspace_link_position_index,
                           where: "link IS NOT NULL AND deleted_at IS NULL",
                           concurrently: true
                         )

    create_if_not_exists index(
                           :objects,
                           [:stored_at],
                           name: :objects_ephemeral_stored_at_index,
                           where: "object_type IN (3, 4, 5, 30, 45) AND deleted_at IS NULL",
                           concurrently: true
                         )
  end

  def down do
    drop_if_exists index(
                     :objects,
                     [:stored_at],
                     name: :objects_ephemeral_stored_at_index,
                     concurrently: true
                   )

    drop_if_exists index(
                     :objects,
                     [:scope_kind, :scope_id, :link, :position],
                     name: :objects_workspace_link_position_index,
                     concurrently: true
                   )

    drop_if_exists index(
                     :objects,
                     [:resource_ids],
                     name: :objects_workspace_resource_ids_gin_index,
                     concurrently: true
                   )

    drop_if_exists index(
                     :objects,
                     [:scope_kind, :scope_id, :object_type, :position],
                     name: :objects_scope_type_position_index,
                     concurrently: true
                   )
  end
end
