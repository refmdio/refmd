defmodule Refmd.Repo.Migrations.AddScopeCheckpoints do
  @moduledoc """
  Adds `scope_checkpoints` to persist binary verified-view checkpoints for
  account and workspace `ScopeServer` processes so cold wakes restore in O(1)
  without re-verifying historical ML-DSA-87 signatures.
  """

  use Ecto.Migration

  def up do
    execute """
    CREATE TABLE scope_checkpoints (
      scope_kind text NOT NULL,
      scope_id bytea NOT NULL,
      position bigint NOT NULL,
      format_version integer NOT NULL,
      account_ids bytea[] NOT NULL DEFAULT '{}',
      bytes bytea NOT NULL,
      updated_at timestamp(6) without time zone NOT NULL,
      PRIMARY KEY (scope_kind, scope_id),
      FOREIGN KEY (scope_kind, scope_id) REFERENCES scopes (kind, scope_id) ON DELETE CASCADE
    )
    """
  end

  def down do
    execute "DROP TABLE IF EXISTS scope_checkpoints"
  end
end
