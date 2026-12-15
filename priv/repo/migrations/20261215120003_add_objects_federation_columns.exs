defmodule Refmd.Repo.Migrations.AddObjectsFederationColumns do
  @moduledoc """
  Adds nullable `objects.entry_hash` and `objects.origin_server` in an isolated
  minimal metadata-only DDL transaction (no other hot tables locked).
  """

  use Ecto.Migration

  def up do
    alter table(:objects) do
      add_if_not_exists :entry_hash, :binary
      add_if_not_exists :origin_server, :text
    end
  end

  def down do
    alter table(:objects) do
      remove_if_exists :origin_server, :text
      remove_if_exists :entry_hash, :binary
    end
  end
end
