defmodule Refmd.Repo.Migrations.AddFederationTables do
  @moduledoc """
  Creates only new federation tables (zero locks on existing hot tables `users`
  and `objects`). Alterations to `users` and `objects` live in separate minimal
  migrations with `CONCURRENTLY` indexes.
  """

  use Ecto.Migration

  def up do
    # 1. Local ML-DSA-87 homeserver signing keys (seeds encrypted at rest).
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

    # Guarantees at most one active signing key per server_name across concurrent multi-replica boots.
    create unique_index(:server_signing_keys, [:server_name],
             name: :server_signing_keys_one_active_index,
             where: "active = true"
           )

    # 2. TOFU-pinned remote server ML-DSA-87 verify keys.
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

    # 3. Multi-replica S2S nonce replay table (prevents cross-replica replay and ETS wipe DoS).
    create table(:federation_s2s_nonces, primary_key: false) do
      add :origin, :text, null: false, primary_key: true
      add :nonce, :binary, null: false, primary_key: true
      add :expires_at, :utc_datetime_usec, null: false
    end

    create index(:federation_s2s_nonces, [:expires_at])

    # 4. Stage-1 consent-first federated invitations held before DAG join.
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

    # 5. Remote homeservers participating in each replicated workspace.
    create table(:workspace_federation_peers, primary_key: false) do
      add :workspace, :binary, null: false, primary_key: true
      add :server_name, :text, null: false, primary_key: true
      add :last_synced_position, :bigint, null: false, default: 0
      add :last_seen_at, :utc_datetime_usec

      timestamps(type: :utc_datetime_usec)
    end

    create index(:workspace_federation_peers, [:server_name])

    # 6. Persistent S2S transaction delivery outbox with priority & backoff.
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

    # 7. Verified remote account routing metadata (`@localpart:server` -> account).
    create table(:remote_accounts, primary_key: false) do
      add :account_id, :binary, null: false, primary_key: true
      add :home_server, :text, null: false
      add :handle, :citext
      add :last_fetched_at, :utc_datetime_usec, null: false

      timestamps(type: :utc_datetime_usec)
    end

    create index(:remote_accounts, [:home_server])
    create index(:remote_accounts, [:handle])

    # 8. 30-day removal proof retained after last local member leaves and the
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
    drop table(:federation_s2s_nonces)
    drop table(:federation_server_keys)
    drop table(:server_signing_keys)
  end
end
