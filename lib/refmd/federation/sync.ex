defmodule Refmd.Federation.Sync do
  @moduledoc """
  Full-mesh S2S workspace replication, join handshake, causal DAG backfill,
  manifest-verified remote attachment chunk fetching, peer membership tracking,
  and asynchronous last-local-member leave cleanup with 30-day removal proofs.
  """

  import Ecto.Query

  alias Refmd.Federation.{Accounts, Config, HttpClient}
  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.{Attachments, Codec, ObjectType, Objects, Quotas, Scopes}

  require ObjectType

  @max_txn_objects 200
  @max_join_objects 1_000
  @max_account_records_items 64
  @max_backfill_limit 200
  @max_backfill_bytes 8 * 1024 * 1024
  @backfill_cooldown_ms 10_000
  @cooldown_table :refmd_federation_cooldowns
  @proof_ttl_days 30

  ## Peer membership & ACL

  @doc """
  Checks whether `origin_server` is currently an authorized participating peer
  of `workspace` (owns at least one active non-local member in the resolved
  workspace state whose verified `AccountLog.home_server()` or authenticated
  `remote_accounts` record matches `origin_server`). Servers with zero active
  members are rejected (`false`).
  """
  @spec authorized_peer?(binary(), String.t()) :: boolean()
  def authorized_peer?(<<_::128>> = workspace, origin_server) when is_binary(origin_server) do
    origin = String.downcase(String.trim(origin_server))

    # Fast-reject nonexistent workspaces via PK lookup before calling `Scopes.view`
    # so uninvited peers cannot spawn zombie idle `ScopeServer` processes.
    if not Repo.exists?(
         from(s in "scopes",
           where: s.kind == "workspace" and s.scope_id == ^workspace and s.last_position > 0,
           select: 1,
           limit: 1
         )
       ) do
      false
    else
      case Scopes.view(:workspace, workspace) do
        {:ok, view} when view != nil ->
          state = Protocol.federated_workspace_view_state(view)
          servers = Protocol.federated_workspace_view_participating_servers(view)

          cond do
            state.deleted ->
              false

            origin in servers ->
              true

            true ->
              member_ids = Enum.map(state.members, &elem(&1, 0))
              remote_member_ids = Enum.reject(member_ids, &Accounts.local_account?/1)

              remote_member_ids != [] and
                from(r in "remote_accounts",
                  where: r.account_id in ^remote_member_ids and r.home_server == ^origin,
                  select: 1,
                  limit: 1
                )
                |> Repo.exists?()
          end

        _ ->
          false
      end
    end
  end

  def authorized_peer?(_, _), do: false

  @doc "Registers `server_name` as a participating peer of `workspace`."
  @spec register_peer(binary(), String.t()) :: :ok
  def register_peer(<<_::128>> = workspace, server_name) when is_binary(server_name) do
    server = String.downcase(String.trim(server_name))

    if server != Config.server_name() and Protocol.validate_server_name(server) do
      now = DateTime.utc_now()

      Repo.insert_all(
        "workspace_federation_peers",
        [
          %{
            workspace: workspace,
            server_name: server,
            last_synced_position: 0,
            last_seen_at: now,
            inserted_at: now,
            updated_at: now
          }
        ],
        on_conflict: {:replace, [:last_seen_at, :updated_at]},
        conflict_target: [:workspace, :server_name]
      )

      Refmd.Federation.State.invalidate_cached_peers(workspace)
    end

    :ok
  end

  @doc "Lists remote peer server names currently tracked for `workspace`."
  @spec list_peers(binary()) :: [String.t()]
  def list_peers(<<_::128>> = workspace) do
    from(p in "workspace_federation_peers",
      where: p.workspace == ^workspace,
      select: p.server_name
    )
    |> Repo.all()
  end

  @doc """
  Reconciles `workspace_federation_peers` against the current resolved workspace
  state. If the last local member has left a federated workspace, dispatches
  asynchronous cleanup (saving 30-day removal proofs for ALL historical local
  members before hard-deleting workspace objects) under `TaskSupervisor` so
  `ScopeServer` never terminates itself synchronously.
  """
  @spec reconcile_peers_and_leave(binary(), term(), [binary()], keyword()) :: :ok
  def reconcile_peers_and_leave(
        <<_::128>> = workspace,
        view,
        _recently_affected \\ [],
        opts \\ []
      )
      when view != nil do
    state = Protocol.federated_workspace_view_state(view)
    member_ids = Enum.map(state.members, &elem(&1, 0))
    remote_member_ids = Enum.reject(member_ids, &Accounts.local_account?/1)
    self_server = Config.server_name()

    from_view = Protocol.federated_workspace_view_participating_servers(view)

    from_cache =
      if remote_member_ids == [] do
        []
      else
        from(r in "remote_accounts",
          where: r.account_id in ^remote_member_ids,
          distinct: true,
          select: r.home_server
        )
        |> Repo.all()
      end

    active_remote_peers =
      (from_view ++ from_cache)
      |> Enum.map(&String.downcase/1)
      |> Enum.reject(&(&1 == self_server or not Protocol.validate_server_name(&1)))
      |> Enum.uniq()

    Enum.each(active_remote_peers, &register_peer(workspace, &1))

    if active_remote_peers == [] do
      from(p in "workspace_federation_peers", where: p.workspace == ^workspace)
      |> Repo.delete_all()
    else
      from(p in "workspace_federation_peers",
        where: p.workspace == ^workspace and p.server_name not in ^active_remote_peers
      )
      |> Repo.delete_all()
    end

    Refmd.Federation.State.invalidate_cached_peers(workspace)

    local_member_exists? =
      member_ids != [] and
        from(u in Refmd.Accounts.User,
          where: u.account_id in ^member_ids and is_nil(u.disabled_at),
          select: 1,
          limit: 1
        )
        |> Repo.exists?()

    if not Keyword.get(opts, :importing, false) and not local_member_exists? and not state.deleted and
         active_remote_peers != [] do
      Task.Supervisor.start_child(Refmd.Federation.TaskSupervisor, fn ->
        handle_last_local_member_left(workspace)
      end)
    end

    :ok
  end

  @doc false
  def handle_last_local_member_left(workspace) do
    # Re-check that zero local members remain before purging.
    still_no_local? =
      case Scopes.view(:workspace, workspace) do
        {:ok, view} when view != nil ->
          state = Protocol.federated_workspace_view_state(view)
          member_ids = Enum.map(state.members, &elem(&1, 0))

          not state.deleted and
            not (member_ids != [] and
                   from(u in Refmd.Accounts.User,
                     where: u.account_id in ^member_ids and is_nil(u.disabled_at),
                     select: 1,
                     limit: 1
                   )
                   |> Repo.exists?())

        _ ->
          false
      end

    if still_no_local? do
      expires_at = DateTime.add(DateTime.utc_now(), @proof_ttl_days * 86_400, :second)
      now = DateTime.utc_now()

      auth_entries =
        from(o in "objects",
          where:
            o.scope_kind == "workspace" and o.scope_id == ^workspace and
              o.object_type in ^ObjectType.authorization_types(),
          order_by: o.position,
          select: {o.position, o.stored_at, o.object_type, o.bytes, o.account_ids}
        )
        |> Repo.all()

      account_ids =
        auth_entries
        |> Enum.flat_map(fn {_, _, _, _, ids} -> ids || [] end)
        |> Enum.uniq()

      # Store 30-day removal proofs for ALL historical local principals so earlier
      # offline-removed local devices also receive verified removal proofs.
      local_removed =
        if account_ids == [] do
          []
        else
          from(u in Refmd.Accounts.User,
            where: u.account_id in ^account_ids,
            select: u.account_id
          )
          |> Repo.all()
        end

      if auth_entries != [] and local_removed != [] do
        entries_batch =
          auth_entries
          |> Enum.map(fn {pos, stored, type, bytes, _} ->
            {pos, Objects.to_unix_ms(stored), type, bytes}
          end)
          |> Codec.encode_batch(true)

        accounts_json =
          account_ids
          |> Enum.map(fn id ->
            %{
              "account" => Base.url_encode64(id, padding: false),
              "records" => Base.encode64(Objects.account_log_batch(id))
            }
          end)
          |> Jason.encode!()

        rows =
          Enum.map(local_removed, fn acct ->
            %{
              id: Ecto.UUID.bingenerate(),
              workspace: workspace,
              account: acct,
              entries_batch: entries_batch,
              accounts_json: accounts_json,
              expires_at: expires_at,
              inserted_at: now,
              updated_at: now
            }
          end)

        Repo.insert_all("removed_workspace_proofs", rows,
          on_conflict: {:replace, [:entries_batch, :accounts_json, :expires_at, :updated_at]},
          conflict_target: [:workspace, :account]
        )
      end

      from(p in "workspace_federation_peers", where: p.workspace == ^workspace)
      |> Repo.delete_all()

      Refmd.Federation.State.invalidate_cached_peers(workspace)

      Refmd.Sync.Retention.purge_workspace(workspace)
    end

    :ok
  end

  @doc "Fetches a stored 30-day removal proof if the workspace was hard-deleted after last local leave."
  @spec stored_removal_proof(binary(), binary()) :: %{entries: binary(), accounts: list()} | nil
  def stored_removal_proof(<<_::128>> = workspace, <<_::128>> = account) do
    now = DateTime.utc_now()

    case Repo.one(
           from(p in "removed_workspace_proofs",
             where: p.workspace == ^workspace and p.account == ^account and p.expires_at > ^now,
             select: {p.entries_batch, p.accounts_json}
           )
         ) do
      {entries_batch, accounts_json} ->
        case Jason.decode(accounts_json) do
          {:ok, accounts} when is_list(accounts) ->
            %{entries: entries_batch, accounts: accounts}

          _ ->
            nil
        end

      nil ->
        nil
    end
  end

  ## Stage 2 Join (Receiver side & Importer side)

  @doc """
  Handles inbound `POST /_refmd/federation/v1/workspaces/:workspace/join`.
  Validates:
  - `accept_entry` is an `AcceptInvite` for `workspace` whose `invitee_account`
    equals `account` (never a local user).
  - `entry_hash` is NOT already stored in `objects` (blocks removed-peer replay).
  - `origin_server` matches `invitee_home_server` (when set) and the invitee's
    verified `AccountLog.home_server()` (when set).
  - Only persists `account_records` and registers `origin_server` as a peer
    AFTER `AcceptInvite` is cryptographically accepted by `ScopeServer`.
  """
  @spec handle_join(String.t(), binary(), map()) :: {:ok, map()} | {:error, atom() | map()}
  def handle_join(origin_server, <<_::128>> = workspace, %{
        "accept_entry" => entry_b64,
        "account" => account_b64,
        "account_records" => records_b64
      })
      when is_binary(entry_b64) and is_binary(account_b64) and is_list(records_b64) do
    with {:ok, entry_bytes} <- Base.decode64(entry_b64),
         {:ok, <<_::128>> = account} <- Base.url_decode64(account_b64, padding: false),
         false <- Accounts.local_account?(account),
         {:ok, records} <- decode_b64_list(records_b64),
         {:ok,
          %{
            workspace: ^workspace,
            operation: "accept_invite",
            author_account: ^account,
            invitee_account: ^account,
            invitee_home_server: invitee_hs,
            entry_hash: entry_hash
          }} <- Protocol.authorization_entry_v2_info(entry_bytes),
         true <- is_nil(invitee_hs) or String.downcase(invitee_hs) == origin_server,
         true <- Objects.exists?(:workspace, workspace),
         false <- entry_hash_exists?(workspace, entry_hash),
         :ok <- Accounts.ingest_account_records(account, records, origin_server),
         :ok <- verify_account_origin(account, origin_server),
         submission =
           Codec.encode_submission([{ObjectType.authorization_entry_v2(), entry_bytes}]),
         {:ok, _positions} <-
           Scopes.submit_federated(:workspace, workspace, submission, account, origin_server) do
      _ = Accounts.upsert_remote_account(account, origin_server)
      register_peer(workspace, origin_server)
      export_state(workspace)
    else
      {:error, %{reason: reason}} -> {:error, reason}
      {:error, reason} -> {:error, reason}
      true -> {:error, :forbidden}
      false -> {:error, :forbidden}
      _ -> {:error, :invalid}
    end
  end

  def handle_join(_origin, _workspace, _params), do: {:error, :invalid}

  defp entry_hash_exists?(workspace, entry_hash) do
    from(o in "objects",
      where:
        o.scope_kind == "workspace" and o.scope_id == ^workspace and
          o.entry_hash == ^entry_hash,
      select: 1,
      limit: 1
    )
    |> Repo.exists?()
  end

  defp verify_account_origin(account, origin_server) do
    case Scopes.view(:account, account) do
      {:ok, view} when view != nil ->
        case Protocol.account_view_home_server(view) do
          nil -> :ok
          hs when hs == origin_server -> :ok
          _ -> {:error, :forbidden}
        end

      _ ->
        {:error, :invalid}
    end
  end

  @doc "Imports initial workspace state returned from `POST /workspaces/:ws/join`."
  @spec import_join_state(binary(), String.t(), map()) :: :ok | {:error, term()}
  def import_join_state(
        <<_::128>> = workspace,
        origin_server,
        %{
          "accounts" => accounts_list,
          "objects" => objects_list,
          "peers" => peers_list
        } = payload
      )
      when is_list(accounts_list) and is_list(objects_list) and is_list(peers_list) do
    with :ok <- import_accounts_payload(accounts_list, origin_server, :join),
         {:ok, decoded_objects} <- decode_typed_objects(objects_list, @max_join_objects * 2),
         :ok <- apply_imported_objects(workspace, decoded_objects, origin_server, importing: true) do
      register_peer(workspace, origin_server)

      Enum.each(peers_list, fn peer ->
        if is_binary(peer) and peer != Config.server_name() and Config.peer_allowed?(peer) do
          register_peer(workspace, peer)
        end
      end)

      if Map.get(payload, "truncated") == true do
        schedule_backfill(workspace, origin_server)
      end

      :ok
    end
  end

  def import_join_state(_workspace, _origin, _payload), do: {:error, :invalid_join_state}

  ## Full-mesh Transaction Receive & Backfill

  @doc """
  Processes an inbound `PUT /_refmd/federation/v1/transactions/:txn_id`.

  Enforces workspace ACL BEFORE accepting any `account_records` (preventing
  unauthenticated `remote_accounts` poisoning), caps transaction sizes
  (`<= 200` objects, `<= 64` account record batches), applies objects in
  batches, and schedules supervised singleflight backfill on `:pending`.
  """
  @spec receive_transaction(String.t(), String.t(), map()) :: {:ok, map()} | {:error, atom()}
  def receive_transaction(origin_server, _txn_id, payload) when is_map(payload) do
    acct_records = Map.get(payload, "account_records", [])

    case Map.get(payload, "workspace") do
      nil ->
        # Priority AccountRecord-only push: only accept records for accounts
        # that ALREADY participate in a workspace with `origin_server` and whose
        # verified home_server matches `origin_server`.
        with :ok <- import_accounts_payload(acct_records, origin_server, :priority_only) do
          {:ok, %{accepted: 0, pending: 0}}
        end

      ws_b64 when is_binary(ws_b64) ->
        with {:ok, <<_::128>> = workspace} <- Base.url_decode64(ws_b64, padding: false),
             true <- authorized_peer?(workspace, origin_server),
             :ok <- import_accounts_payload(acct_records, origin_server, {:workspace, workspace}),
             {:ok, objects} <-
               decode_typed_objects(Map.get(payload, "objects", []), @max_txn_objects) do
          apply_transaction_objects(workspace, objects, origin_server)
        else
          false -> {:error, :forbidden}
          {:error, reason} -> {:error, reason}
          _ -> {:error, :invalid}
        end

      _ ->
        {:error, :invalid}
    end
  end

  def receive_transaction(_origin, _txn_id, _payload), do: {:error, :invalid}

  defp apply_transaction_objects(_workspace, [], _origin), do: {:ok, %{accepted: 0, pending: 0}}

  defp apply_transaction_objects(workspace, objects, origin_server) do
    # Try submitting chunks of up to 50 objects in a single transaction first;
    # fall back to item-by-item only when a chunk rejects so valid objects apply
    # and pending ones trigger bounded backfill.
    {accepted, pending} =
      objects
      |> Enum.chunk_every(50)
      |> Enum.reduce({0, 0}, fn chunk, {acc_ok, acc_pending} ->
        submission = Codec.encode_submission(chunk)

        case Scopes.submit_federated(:workspace, workspace, submission, nil, origin_server) do
          {:ok, _positions} ->
            {acc_ok + length(chunk), acc_pending}

          {:error, _} ->
            Enum.reduce(chunk, {acc_ok, acc_pending}, fn {type, bytes}, {ok_n, pend_n} ->
              sub = Codec.encode_submission([{type, bytes}])

              case Scopes.submit_federated(:workspace, workspace, sub, nil, origin_server) do
                {:ok, _} -> {ok_n + 1, pend_n}
                {:error, %{reason: :pending}} -> {ok_n, pend_n + 1}
                {:error, _} -> {ok_n, pend_n}
              end
            end)
        end
      end)

    if pending > 0 do
      schedule_backfill(workspace, origin_server)
    end

    {:ok, %{accepted: accepted, pending: pending}}
  end

  defp schedule_backfill(workspace, origin_server) do
    now_ms = Refmd.Clock.now_ms()
    key = {:backfill, workspace, origin_server}

    case :ets.lookup(@cooldown_table, key) do
      [{_, until_ms}] when until_ms > now_ms ->
        :ok

      _ ->
        Refmd.Federation.State.put_cooldown(key, now_ms + @backfill_cooldown_ms, now_ms)

        Task.Supervisor.start_child(Refmd.Federation.TaskSupervisor, fn ->
          backfill_from_peer(workspace, origin_server)
        end)

        :ok
    end
  end

  @doc """
  Exports the current DAG heads, participating peers, verified account logs,
  and non-deleted workspace objects for `GET /workspaces/:ws/state` and
  `POST /workspaces/:ws/join`.
  """
  @spec export_state(binary()) :: {:ok, map()} | {:error, :not_found}
  def export_state(<<_::128>> = workspace) do
    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        state = Protocol.federated_workspace_view_state(view)
        heads = Enum.map(state.heads, &Base.encode64/1)
        peers = Enum.uniq([Config.server_name() | list_peers(workspace)])

        principal_ids = Objects.workspace_principals(workspace)

        accounts =
          Enum.map(principal_ids, fn id ->
            %{
              "account" => Base.url_encode64(id, padding: false),
              "home_server" => account_home_server(id),
              "records" => Accounts.export_account_records_b64(id)
            }
          end)

        # Always include the complete workspace authorization DAG so the joining
        # member's `AcceptInvite` and current DAG heads are never truncated on
        # workspaces with >= `@max_join_objects` content objects.
        auth_types = ObjectType.authorization_types()

        auth_rows =
          from(o in "objects",
            where:
              o.scope_kind == "workspace" and o.scope_id == ^workspace and
                o.object_type in ^auth_types and is_nil(o.deleted_at),
            order_by: o.position,
            limit: ^(@max_join_objects + 1),
            select: {o.position, o.object_type, o.bytes}
          )
          |> Repo.all()

        content_rows =
          from(o in "objects",
            where:
              o.scope_kind == "workspace" and o.scope_id == ^workspace and
                o.object_type not in ^auth_types and is_nil(o.deleted_at),
            order_by: o.position,
            limit: ^(@max_join_objects + 1),
            select: {o.position, o.object_type, o.bytes}
          )
          |> Repo.all()

        truncated? =
          length(auth_rows) > @max_join_objects or length(content_rows) > @max_join_objects

        objects =
          (Enum.take(auth_rows, @max_join_objects) ++ Enum.take(content_rows, @max_join_objects))
          |> Enum.sort_by(&elem(&1, 0))
          |> Enum.map(fn {_pos, type, bytes} ->
            %{"type" => type, "bytes" => Base.encode64(bytes)}
          end)

        {:ok,
         %{
           "workspace" => Base.url_encode64(workspace, padding: false),
           "is_v2" => state.is_v2,
           "truncated" => truncated?,
           "heads" => heads,
           "peers" => peers,
           "accounts" => accounts,
           "objects" => objects
         }}

      _ ->
        {:error, :not_found}
    end
  end

  @doc """
  Computes up to `limit` causal DAG entries missing from `known_heads` (bounded
  to `@max_backfill_limit` entries and `@max_backfill_bytes` total payload) for
  `POST /_refmd/federation/v1/workspaces/:workspace/missing`. Resolves legacy v1
  authorization entries even when `entry_hash IS NULL`.
  """
  @spec export_missing(binary(), [binary()], pos_integer()) :: {:ok, map()} | {:error, :not_found}
  def export_missing(<<_::128>> = workspace, known_heads, limit) do
    capped_limit = min(max(limit, 1), @max_backfill_limit)

    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        missing_hashes =
          Protocol.federated_workspace_view_missing_entries(view, known_heads, capped_limit)

        rows =
          if missing_hashes == [] do
            []
          else
            by_hash =
              from(o in "objects",
                where:
                  o.scope_kind == "workspace" and o.scope_id == ^workspace and
                    o.entry_hash in ^missing_hashes and is_nil(o.deleted_at),
                select: {o.entry_hash, o.object_type, o.bytes, o.account_ids}
              )
              |> Repo.all()
              |> Map.new(fn {h, type, bytes, accts} -> {h, {type, bytes, accts}} end)

            # Backfill-safe lookup for pre-migration legacy v1 rows with `entry_hash IS NULL`.
            by_hash =
              if map_size(by_hash) < length(missing_hashes) do
                v1_rows =
                  from(o in "objects",
                    where:
                      o.scope_kind == "workspace" and o.scope_id == ^workspace and
                        o.object_type == ^ObjectType.authorization_entry() and
                        is_nil(o.entry_hash) and is_nil(o.deleted_at),
                    select: {o.object_type, o.bytes, o.account_ids}
                  )
                  |> Repo.all()

                Enum.reduce(v1_rows, by_hash, fn {type, bytes, accts}, acc ->
                  case Protocol.authorization_entry_v1_info(bytes) do
                    {:ok, %{entry_hash: h}} -> Map.put_new(acc, h, {type, bytes, accts})
                    _ -> acc
                  end
                end)
              else
                by_hash
              end

            Enum.reduce_while(missing_hashes, {[], 0, MapSet.new()}, fn hash,
                                                                        {acc, bytes_so_far,
                                                                         accts_acc} ->
              case Map.get(by_hash, hash) do
                {type, bytes, accts}
                when bytes_so_far + byte_size(bytes) <= @max_backfill_bytes ->
                  {:cont,
                   {[
                      %{
                        "type" => type,
                        "bytes" => Base.encode64(bytes),
                        "entry_hash" => Base.encode64(hash)
                      }
                      | acc
                    ], bytes_so_far + byte_size(bytes),
                    MapSet.union(accts_acc, MapSet.new(accts || []))}}

                _ ->
                  {:halt, {acc, bytes_so_far, accts_acc}}
              end
            end)
          end

        {objects, accts_set} =
          case rows do
            [] -> {[], MapSet.new()}
            {objs, _total, set} -> {Enum.reverse(objs), set}
          end

        accounts =
          accts_set
          |> MapSet.to_list()
          |> Enum.map(fn id ->
            %{
              "account" => Base.url_encode64(id, padding: false),
              "home_server" => account_home_server(id),
              "records" => Accounts.export_account_records_b64(id)
            }
          end)

        {:ok, %{"objects" => objects, "accounts" => accounts}}

      _ ->
        {:error, :not_found}
    end
  end

  @doc "Performs bounded causal DAG backfill for `workspace` from `peer_server`."
  @spec backfill_from_peer(binary(), String.t()) :: :ok | {:error, term()}
  def backfill_from_peer(<<_::128>> = workspace, peer_server) when is_binary(peer_server) do
    with {:ok, view} when view != nil <- Scopes.view(:workspace, workspace),
         state = Protocol.federated_workspace_view_state(view),
         ws_b64 = Base.url_encode64(workspace, padding: false),
         path = "/_refmd/federation/v1/workspaces/#{ws_b64}/missing",
         payload =
           Jason.encode!(%{
             "known_heads" => Enum.map(state.heads, &Base.encode64/1),
             "limit" => @max_backfill_limit
           }),
         {:ok, %{status: 200, body: body}} <-
           HttpClient.signed_request(:post, peer_server, path, payload,
             deadline_ms: 10_000,
             body_limit: @max_backfill_bytes
           ),
         {:ok, %{"objects" => objs, "accounts" => accts}} <- Jason.decode(body),
         :ok <- import_accounts_payload(accts, peer_server, {:workspace, workspace}),
         {:ok, decoded} <- decode_typed_objects(objs, @max_backfill_limit) do
      apply_imported_objects(workspace, decoded, peer_server, importing: true)
    else
      _ -> {:error, :backfill_failed}
    end
  end

  @doc """
  Manifest-verified on-demand S2S attachment chunk fetch from participating peer
  servers.

  1. Looks up the stored `AttachmentManifest` / `AttachmentManifestV2` for
     `(workspace, attachment)` — rejects unknown attachments or out-of-range
     `index >= chunk_count`.
  2. Prefers the manifest's `origin_server`, then other participating peers.
  3. Fetches all `0..(chunk_count - 1)` chunks from a candidate peer and
     cryptographically verifies the complete sequence against
     `Protocol.attachment_manifest[_v2]_check/2` (`complete == true`) BEFORE
     persisting any chunk to storage (eliminating cache poisoning and storage
     flooding).
  """
  @spec fetch_remote_chunk(binary(), binary(), non_neg_integer()) ::
          {:ok, binary()} | {:error, :not_found}
  def fetch_remote_chunk(<<_::128>> = workspace, <<_::128>> = attachment, index)
      when is_integer(index) and index >= 0 do
    with true <- Config.enabled?(),
         {:ok,
          %{
            position: manifest_pos,
            type: manifest_type,
            bytes: manifest_bytes,
            chunk_count: count,
            origin: origin
          }} <-
           find_stored_manifest(workspace, attachment),
         true <- index < count and count > 0 and count <= Attachments.max_chunks(),
         peers = prioritized_peers(workspace, origin),
         true <- peers != [] do
      Enum.find_value(peers, {:error, :not_found}, fn peer ->
        with {:ok, chunks, total_bytes} <-
               download_all_chunks(peer, workspace, attachment, count),
             true <- verify_manifest_chunks(manifest_type, manifest_bytes, chunks),
             :ok <- Quotas.check(:workspace, workspace, total_bytes) do
          chunks
          |> Enum.with_index()
          |> Enum.each(fn {data, idx} ->
            _ = Attachments.cache_federated_chunk(workspace, attachment, idx, data, manifest_pos)
          end)

          {:ok, Enum.at(chunks, index)}
        else
          _ -> nil
        end
      end)
    else
      _ -> {:error, :not_found}
    end
  end

  defp find_stored_manifest(workspace, attachment) do
    manifest_types = [ObjectType.attachment_manifest(), ObjectType.attachment_manifest_v2()]

    from(o in "objects",
      where:
        o.scope_kind == "workspace" and o.scope_id == ^workspace and
          o.object_type in ^manifest_types and is_nil(o.deleted_at),
      order_by: [desc: o.position],
      select: {o.position, o.object_type, o.bytes, o.origin_server}
    )
    |> Repo.all()
    |> Enum.find_value({:error, :not_found}, fn {pos, type, bytes, origin} ->
      check =
        if type == ObjectType.attachment_manifest_v2(),
          do: Protocol.attachment_manifest_v2_check(bytes, []),
          else: Protocol.attachment_manifest_check(bytes, [])

      case check do
        {:ok, ^attachment, _resource, count, _} ->
          {:ok, %{position: pos, type: type, bytes: bytes, chunk_count: count, origin: origin}}

        _ ->
          nil
      end
    end)
  end

  defp prioritized_peers(workspace, origin) do
    peers = list_peers(workspace)

    if is_binary(origin) and origin in peers do
      [origin | Enum.reject(peers, &(&1 == origin))]
    else
      peers
    end
  end

  defp download_all_chunks(peer, workspace, attachment, count) do
    ws_b64 = Base.url_encode64(workspace, padding: false)
    att_b64 = Base.url_encode64(attachment, padding: false)
    max_chunk = Attachments.max_chunk()
    max_total = Attachments.max_bytes() + count * 1024

    Enum.reduce_while(0..(count - 1), {:ok, [], 0}, fn idx, {:ok, acc, total} ->
      path = "/_refmd/federation/v1/workspaces/#{ws_b64}/attachments/#{att_b64}/chunks/#{idx}"

      case HttpClient.signed_request(:get, peer, path, nil,
             deadline_ms: 10_000,
             body_limit: max_chunk + 1024
           ) do
        {:ok, %{status: 200, body: data}}
        when is_binary(data) and byte_size(data) > 0 and byte_size(data) <= max_chunk ->
          next_total = total + byte_size(data)

          if next_total <= max_total and
               Quotas.check(:workspace, workspace, next_total) == :ok do
            {:cont, {:ok, [data | acc], next_total}}
          else
            {:halt, :error}
          end

        _ ->
          {:halt, :error}
      end
    end)
    |> case do
      {:ok, chunks, total} -> {:ok, Enum.reverse(chunks), total}
      :error -> :error
    end
  end

  defp verify_manifest_chunks(ObjectType.attachment_manifest_v2(), manifest_bytes, chunks) do
    match?({:ok, _, _, _, true}, Protocol.attachment_manifest_v2_check(manifest_bytes, chunks))
  end

  defp verify_manifest_chunks(ObjectType.attachment_manifest(), manifest_bytes, chunks) do
    match?({:ok, _, _, _, true}, Protocol.attachment_manifest_check(manifest_bytes, chunks))
  end

  ## Account records import (strictly verified — NEVER trusts untrusted JSON home_server)

  defp import_accounts_payload(list, origin_server, context)
       when is_list(list) and length(list) <= @max_account_records_items do
    Enum.reduce_while(list, :ok, fn item, :ok ->
      with %{"account" => acct_b64, "records" => recs_b64} <- item,
           {:ok, <<_::128>> = account} <- Base.url_decode64(acct_b64, padding: false),
           {:ok, records} <- decode_b64_list(recs_b64),
           :ok <- check_account_import_allowed(account, origin_server, context),
           :ok <- Accounts.ingest_account_records(account, records, origin_server) do
        # Derive home_server EXCLUSIVELY from the cryptographically verified AccountLog.
        with {:ok, view} when view != nil <- Scopes.view(:account, account),
             verified_hs when is_binary(verified_hs) <- Protocol.account_view_home_server(view) do
          _ = Accounts.upsert_remote_account(account, verified_hs)
        end

        {:cont, :ok}
      else
        _ -> {:halt, {:error, :invalid_account_records}}
      end
    end)
  end

  defp import_accounts_payload(_, _, _), do: {:error, :invalid_account_records}

  defp check_account_import_allowed(_account, _origin, :join), do: :ok
  defp check_account_import_allowed(_account, _origin, {:workspace, _ws}), do: :ok

  defp check_account_import_allowed(account, origin_server, :priority_only) do
    # Only allow priority-only AccountRecord pushes from a server that already
    # shares a workspace with this account (or is its verified home server).
    known_hs =
      case Scopes.view(:account, account) do
        {:ok, view} when view != nil -> Protocol.account_view_home_server(view)
        _ -> nil
      end

    cached_hs = Accounts.remote_home_server(account)

    if known_hs == origin_server or cached_hs == origin_server do
      :ok
    else
      {:error, :forbidden}
    end
  end

  defp decode_typed_objects(list, max_len) when is_list(list) and length(list) <= max_len do
    Enum.reduce_while(list, {:ok, []}, fn item, {:ok, acc} ->
      with %{"type" => type, "bytes" => b64} when is_integer(type) and is_binary(b64) <- item,
           {:ok, bytes} <- Base.decode64(b64) do
        {:cont, {:ok, [{type, bytes} | acc]}}
      else
        _ -> {:halt, {:error, :invalid_objects}}
      end
    end)
    |> case do
      {:ok, acc} -> {:ok, Enum.reverse(acc)}
      err -> err
    end
  end

  defp decode_typed_objects(_, _), do: {:error, :too_many_objects}

  defp apply_imported_objects(_workspace, [], _origin, _opts), do: :ok

  defp apply_imported_objects(workspace, objects, origin_server, opts) do
    Enum.reduce_while(objects, :ok, fn {type, bytes}, :ok ->
      submission = Codec.encode_submission([{type, bytes}])

      case Scopes.submit_federated(:workspace, workspace, submission, nil, origin_server, opts) do
        {:ok, _} -> {:cont, :ok}
        {:error, %{reason: :duplicate}} -> {:cont, :ok}
        {:error, reason} -> {:halt, {:error, reason}}
      end
    end)
  end

  defp decode_b64_list(list) when is_list(list) and length(list) <= 256 do
    Enum.reduce_while(list, {:ok, []}, fn item, {:ok, acc} ->
      if is_binary(item) do
        case Base.decode64(item) do
          {:ok, bin} -> {:cont, {:ok, [bin | acc]}}
          :error -> {:halt, {:error, :invalid}}
        end
      else
        {:halt, {:error, :invalid}}
      end
    end)
    |> case do
      {:ok, acc} -> {:ok, Enum.reverse(acc)}
      err -> err
    end
  end

  defp decode_b64_list(_), do: {:error, :invalid}

  defp account_home_server(account) do
    case Scopes.view(:account, account) do
      {:ok, view} when view != nil ->
        Protocol.account_view_home_server(view) || Accounts.remote_home_server(account) ||
          Config.server_name()

      _ ->
        Accounts.remote_home_server(account) || Config.server_name()
    end
  end
end
