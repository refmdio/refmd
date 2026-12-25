defmodule Refmd.Repo.Migrations.AddObjectsWorkspaceAuthAccountIdsGinIndex do
  @moduledoc """
  Creates a partial GIN index on `objects (account_ids)` for workspace
  authorization entries (`object_type IN (16, 32)`) concurrently so account
  membership queries avoid sequential scans without taking write locks during
  rollout.
  """

  use Ecto.Migration

  @disable_ddl_transaction true
  @disable_migration_lock true

  def up do
    create_if_not_exists index(
                           :objects,
                           [:account_ids],
                           name: :objects_workspace_auth_account_ids_gin_index,
                           using: :gin,
                           where: "scope_kind = 'workspace' AND object_type IN (16, 32)",
                           concurrently: true
                         )
  end

  def down do
    drop_if_exists index(
                     :objects,
                     [:account_ids],
                     name: :objects_workspace_auth_account_ids_gin_index,
                     concurrently: true
                   )
  end
end
