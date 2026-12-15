defmodule Refmd.Repo.Migrations.AddUsersHandleIndex do
  @moduledoc """
  Creates the partial unique index `users_unique_handle_index` concurrently so
  zero write locks are taken on `users` during rollout.
  """

  use Ecto.Migration

  @disable_ddl_transaction true
  @disable_migration_lock true

  def up do
    create_if_not_exists unique_index(:users, [:handle],
                           name: :users_unique_handle_index,
                           where: "handle IS NOT NULL",
                           concurrently: true
                         )
  end

  def down do
    drop_if_exists unique_index(:users, [:handle],
                     name: :users_unique_handle_index,
                     concurrently: true
                   )
  end
end
