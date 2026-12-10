defmodule Refmd.Repo.Migrations.AddClusterNodes do
  use Ecto.Migration

  def change do
    create table(:cluster_nodes, primary_key: false) do
      add :name, :text, primary_key: true
      add :seen_at, :bigint, null: false
    end

    create index(:cluster_nodes, [:seen_at])
  end
end
