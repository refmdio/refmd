defmodule Refmd.Repo.Migrations.AddServerRequests do
  @moduledoc "Hashes of accepted server requests, kept for ten minutes against replay."

  use Ecto.Migration

  def change do
    create table(:server_requests, primary_key: false) do
      add :hash, :binary, primary_key: true
      add :accepted_at, :utc_datetime_usec, null: false
    end

    create index(:server_requests, [:accepted_at])
  end
end
