defmodule Refmd.Repo.Migrations.AddObjectsEntryHashIndex do
  @moduledoc """
  Creates the partial `objects (scope_kind, scope_id, entry_hash)` index
  concurrently so zero write locks are acquired on `objects` during rollout.
  """

  use Ecto.Migration

  @disable_ddl_transaction true
  @disable_migration_lock true

  def up do
    create_if_not_exists index(
                           :objects,
                           [:scope_kind, :scope_id, :entry_hash],
                           name: :objects_scope_entry_hash_index,
                           where: "entry_hash IS NOT NULL",
                           concurrently: true
                         )
  end

  def down do
    drop_if_exists index(
                     :objects,
                     [:scope_kind, :scope_id, :entry_hash],
                     name: :objects_scope_entry_hash_index,
                     concurrently: true
                   )
  end
end
