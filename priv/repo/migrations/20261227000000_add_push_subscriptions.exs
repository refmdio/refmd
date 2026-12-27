defmodule Refmd.Repo.Migrations.AddPushSubscriptions do
  use Ecto.Migration

  def change do
    create table(:push_subscriptions, primary_key: false) do
      add :id, :binary_id, primary_key: true
      add :user_id, references(:users, type: :binary_id, on_delete: :delete_all), null: false
      add :endpoint, :text, null: false
      add :p256dh, :text, null: false
      add :auth, :text, null: false

      timestamps(type: :utc_datetime_usec)
    end

    create unique_index(:push_subscriptions, [:user_id, :endpoint])
    create index(:push_subscriptions, [:user_id, :updated_at])
  end
end
