defmodule Refmd.Repo.Migrations.UpgradeAttestoPhoenixTo62 do
  use Ecto.Migration

  def up do
    prefix = effective_prefix(nil)

    create_if_not_exists table(:attesto_access_token_links, primary_key: false, prefix: prefix) do
      add :jti, :string, size: 255, primary_key: true, null: false
      add :family_id, :string, size: 255, null: false
      add :expires_at, :utc_datetime, null: false

      timestamps(updated_at: false, type: :utc_datetime)
    end

    create_if_not_exists index(:attesto_access_token_links, [:family_id], prefix: prefix)
    create_if_not_exists index(:attesto_access_token_links, [:expires_at], prefix: prefix)
  end

  def down do
    prefix = effective_prefix(nil)
    drop_if_exists table(:attesto_access_token_links, prefix: prefix)
  end

  defp effective_prefix(explicit_prefix) do
    cond do
      is_binary(explicit_prefix) and byte_size(explicit_prefix) > 0 ->
        explicit_prefix

      migrator_prefix = Ecto.Migration.prefix() ->
        migrator_prefix

      true ->
        repo().config()[:migration_default_prefix]
    end
  end
end
