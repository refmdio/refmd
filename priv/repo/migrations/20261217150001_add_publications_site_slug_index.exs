defmodule Refmd.Repo.Migrations.AddPublicationsSiteSlugIndex do
  use Ecto.Migration

  @disable_ddl_transaction true
  @disable_migration_lock true

  def change do
    create index(:publications, [:site_slug], concurrently: true)
  end
end
