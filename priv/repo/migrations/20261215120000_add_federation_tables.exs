defmodule Refmd.Repo.Migrations.AddFederationTables do
  @moduledoc """
  Additive, non-destructive schema additions for decentralized E2EE federation
  (Phase 3). Every column added to existing tables (`users`, `objects`) is
  nullable so PostgreSQL executes it as an O(1) metadata-only change with zero
  table rewrite.
  """

  use Ecto.Migration

  def up do
    # 1. Opt-in federated handle on `users` (`@localpart:server_name`).
    alter table(:users) do
      add :handle, :citext
    end

    create unique_index(:users, [:handle],
             name: :users_unique_handle_index,
             where: "handle IS NOT NULL"
           )

    # 2. Content-addressed DAG entry hash and origin homeserver on `objects`.
    alter table(:objects) do
      add :entry_hash, :binary
      add :origin_server, :text
    end

    # 3. Local ML-DSA-87 homeserver signing keys (seeds encrypted at rest).
    create table(:server_signing_keys, primary_key: false) do
      add :key_id, :text, null: false, primary_key: true
      add :server_name, :text, null: false
      add :public_key, :binary, null: false
      add :encrypted_seed, :binary, null: false
      add :active, :boolean, null: false, default: true
      add :valid_until, :utc_datetime_usec, null: false
      add :expired_at, :utc_datetime_usec

      timestamps(type: :utc_datetime_usec)
    end

    create index(:server_signing_keys, [:server_name, :active])

    # 4. TOFU-pinned remote server ML-DSA-87 verify keys.
    create table(:federation_server_keys, primary_key: false) do
      add :server_name, :text, null: false, primary_key: true
      add :key_id, :text, null: false, primary_key: true
      add :public_key, :binary, null: false
      add :valid_until, :utc_datetime_usec, null: false
      add :expired_at, :utc_datetime_usec
      add :raw_document, :binary
      add :pinned_at, :utc_datetime_usec, null: false

      timestamps(type: :utc_datetime_usec)
    end

    create index(:federation_server_keys, [:server_name, :valid_until])

    # 5. Stage-1 consent-first federated invitations held before DAG join.
    create table(:federated_invites, primary_key: false) do
      add :id, :binary_id, null: false, primary_key: true
      add :invite_hash, :binary, null: false
      add :workspace, :binary, null: false
      add :invitee_account, :binary, null: false
      add :inviter_account, :binary, null: false
      add :inviter_server, :text, null: false
      add :role, :binary, null: false
      add :raw_invite, :binary, null: false
      add :expires_at, :utc_datetime_usec, null: false
      add :status, :text, null: false, default: "pending"

      timestamps(type: :utc_datetime_usec)
    end

    create unique_index(:federated_invites, [:invite_hash],
             name: :federated_invites_unique_hash_index
           )

    create index(:federated_invites, [:invitee_account, :status])
    create index(:federated_invites, [:workspace, :invitee_account])

    # 6. Remote homeservers participating in each replicated workspace.
    create table(:workspace_federation_peers, primary_key: false) do
      add :workspace, :binary, null: false, primary_key: true
      add :server_name, :text, null: false, primary_key: true
      add :last_synced_position, :bigint, null: false, default: 0
      add :last_seen_at, :utc_datetime_usec

      timestamps(type: :utc_datetime_usec)
    end

    create index(:workspace_federation_peers, [:server_name])

    # 7. Persistent S2S transaction delivery outbox with priority & backoff.
    create table(:federation_outbox, primary_key: false) do
      add :id, :bigserial, null: false, primary_key: true
      add :destination, :text, null: false
      add :txn_id, :text, null: false
      add :priority, :integer, null: false, default: 10
      add :workspace, :binary
      add :payload, :binary, null: false
      add :attempts, :integer, null: false, default: 0
      add :next_attempt_at, :utc_datetime_usec, null: false
      add :last_error, :text

      timestamps(type: :utc_datetime_usec)
    end

    create unique_index(:federation_outbox, [:destination, :txn_id],
             name: :federation_outbox_unique_txn_index
           )

    create index(:federation_outbox, [:next_attempt_at, :priority])
    create index(:federation_outbox, [:destination, :next_attempt_at])

    # 8. Cached remote account routing metadata (`@localpart:server` -> account).
    create table(:remote_accounts, primary_key: false) do
      add :account_id, :binary, null: false, primary_key: true
      add :home_server, :text, null: false
      add :handle, :citext
      add :last_fetched_at, :utc_datetime_usec, null: false

      timestamps(type: :utc_datetime_usec)
    end

    create index(:remote_accounts, [:home_server])
    create index(:remote_accounts, [:handle])

    # 9. 30-day removal proof retained after last local member leaves and the
    #    workspace's objects are hard-deleted.
    create table(:removed_workspace_proofs, primary_key: false) do
      add :id, :binary_id, null: false, primary_key: true
      add :workspace, :binary, null: false
      add :account, :binary, null: false
      add :entries_batch, :binary, null: false
      add :accounts_json, :binary, null: false
      add :expires_at, :utc_datetime_usec, null: false

      timestamps(type: :utc_datetime_usec)
    end

    create unique_index(:removed_workspace_proofs, [:workspace, :account],
             name: :removed_workspace_proofs_unique_index
           )

    create index(:removed_workspace_proofs, [:expires_at])
  end

  def down do
    drop table(:removed_workspace_proofs)
    drop table(:remote_accounts)
    drop table(:federation_outbox)
    drop table(:workspace_federation_peers)
    drop table(:federated_invites)
    drop table(:federation_server_keys)
    drop table(:server_signing_keys)

    alter table(:objects) do
      remove :origin_server
      remove :entry_hash
    end

    drop_if_exists unique_index(:users, [:handle], name: :users_unique_handle_index)

    alter table(:users) do
      remove :handle
    end
  end
end
