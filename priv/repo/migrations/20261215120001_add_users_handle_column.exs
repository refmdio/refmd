defmodule Refmd.Repo.Migrations.AddUsersHandleColumn do
  @moduledoc """
  Adds nullable `users.handle` in an isolated minimal metadata-only DDL transaction
  (no other hot tables locked).
  """

  use Ecto.Migration

  def up do
    alter table(:users) do
      add_if_not_exists :handle, :citext
    end
  end

  def down do
    alter table(:users) do
      remove_if_exists :handle, :citext
    end
  end
end
