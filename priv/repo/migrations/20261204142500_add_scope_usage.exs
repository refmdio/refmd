defmodule Refmd.Repo.Migrations.AddScopeUsage do
  @moduledoc "Records each scope's stored bytes and each workspace's creator, for quotas."

  use Ecto.Migration

  def change do
    alter table(:scopes) do
      add :bytes, :bigint, null: false, default: 0
      add :creator, :binary
    end

    create index(:scopes, [:creator])
  end
end
