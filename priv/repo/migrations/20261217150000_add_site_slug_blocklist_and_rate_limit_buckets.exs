defmodule Refmd.Repo.Migrations.AddSiteSlugBlocklistAndRateLimitBuckets do
  use Ecto.Migration

  def change do
    alter table(:publications) do
      add :site_slug, :string
    end

    create table(:publication_sites, primary_key: false) do
      add :site_slug, :string, primary_key: true
      add :workspace, :binary, null: false

      timestamps(type: :utc_datetime_usec)
    end

    create table(:federation_blocked_servers, primary_key: false) do
      add :server_name, :string, primary_key: true
      add :reason, :string

      timestamps(type: :utc_datetime_usec)
    end

    create table(:rate_limit_buckets, primary_key: false) do
      add :key, :text, primary_key: true
      add :count, :bigint, null: false, default: 0
      add :expires_at, :bigint, null: false
    end

    create index(:rate_limit_buckets, [:expires_at])
  end
end
