defmodule Refmd.Repo.Migrations.DropUnusedAshFunctions do
  @moduledoc """
  Drops unused PostgreSQL helper functions left over from the legacy Ash
  initialization migration.
  """

  use Ecto.Migration

  def up do
    execute(
      "DROP FUNCTION IF EXISTS uuid_generate_v7(), ash_raise_error(jsonb), ash_raise_error(jsonb, ANYCOMPATIBLE), ash_elixir_and(BOOLEAN, ANYCOMPATIBLE), ash_elixir_and(ANYCOMPATIBLE, ANYCOMPATIBLE), ash_elixir_or(ANYCOMPATIBLE, ANYCOMPATIBLE), ash_elixir_or(BOOLEAN, ANYCOMPATIBLE), ash_trim_whitespace(text[]), ash_required(ANYCOMPATIBLE, jsonb)"
    )
  end

  def down do
    :ok
  end
end
