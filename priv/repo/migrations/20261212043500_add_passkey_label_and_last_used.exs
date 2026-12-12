defmodule Refmd.Repo.Migrations.AddPasskeyLabelAndLastUsed do
  @moduledoc "Adds user-editable label and last-used timestamp to passkeys."

  use Ecto.Migration

  def change do
    alter table(:passkeys) do
      add :label, :text
      add :last_used_at, :utc_datetime_usec
    end
  end
end
