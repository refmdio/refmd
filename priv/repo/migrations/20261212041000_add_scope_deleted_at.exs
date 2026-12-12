defmodule Refmd.Repo.Migrations.AddScopeDeletedAt do
  @moduledoc "Tracks when a workspace scope was deleted so retention can purge tombstones after the grace period."

  use Ecto.Migration

  def change do
    alter table(:scopes) do
      add :deleted_at, :utc_datetime_usec
    end

    create index(:scopes, [:kind, :deleted_at])
  end
end
