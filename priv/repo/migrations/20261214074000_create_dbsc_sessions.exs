defmodule Refmd.Repo.Migrations.CreateDbscSessions do
  use Ecto.Migration

  def change do
    create table(:dbsc_sessions, primary_key: false) do
      add :id, :binary_id, primary_key: true
      add :session_id, :string, null: false
      add :user_id, references(:users, type: :binary_id, on_delete: :delete_all), null: false
      add :token_jti, :string, null: false
      add :public_key_jwk, :map, null: false
      add :alg, :string, null: false
      add :challenge, :string
      add :challenge_expires_at, :utc_datetime
      add :last_refreshed_at, :utc_datetime, null: false
      add :expires_at, :utc_datetime, null: false
      add :revoked_at, :utc_datetime

      timestamps(type: :utc_datetime)
    end

    create unique_index(:dbsc_sessions, [:session_id])
    create unique_index(:dbsc_sessions, [:token_jti])
    create index(:dbsc_sessions, [:user_id])
  end
end
