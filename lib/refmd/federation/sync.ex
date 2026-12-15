defmodule Refmd.Federation.Sync do
  @moduledoc """
  Full-mesh S2S workspace replication, join handshake, causal DAG backfill,
  authenticated remote attachment chunk fetching, peer membership tracking,
  and last-local-member leave cleanup with 30-day removal proofs.
  """

  import Ecto.Query

  alias Refmd.Federation.{Accounts, Config, HttpClient}
  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.{Attachments, Codec, ObjectType, Objects, Scopes}

  require ObjectType

  @max_txn_objects 200
  @max_backfill_limit 200
  @max_backfill_bytes 8 * 1024 * 1024
  @proof_ttl_days 30

  ## Peer membership & ACL

  @doc """
  Checks whether `origin_server` is currently an authorized participating peer
  of `workspace` (either recorded in `workspace_federation_peers` or owning an
  active member in the resolved workspace state). Servers with zero active
  members are rejected (`false`).
  """
  @spec authorized_peer?(binary(), String.t()) :: boolean()
  def authorized_peer?(<<_::128>> = workspace, origin_server) when is_binary(origin_server) do
    origin = String.downcase(String.trim(origin_server))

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
            # Also check active members whose cached remote_accounts home_server matches.
            member_ids = Enum.map(state.members, &elem(&1, 0))

            if member_ids == [] do
              false
            else
              from(r in "remote_accounts",
                where: r.account_id in ^member_ids and r.home_server == ^origin,
                select: 1,
                limit: 1
              )
              |> Repo.exists?()
            end
        end

      _ ->
        false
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
  state, and if the last local member has left the workspace (zero active local
  members remain), saves 30-day removal proofs in `removed_workspace_proofs` and
  hard-deletes the workspace's local objects so re-joining later never hits
  stale soft-deleted `digest` residue.
  """
  @spec reconcile_peers_and_leave(binary(), term(), [binary()]) :: :ok
  def reconcile_peers_and_leave(<<_::128>> = workspace, view, recently_affected_accounts \\ [])
      when view != nil do
    state = Protocol.federated_workspace_view_state(view)
    member_ids = Enum.map(state.members, &elem(&1, 0))
    self_server = Config.server_name()

    # Determine participating remote servers from verified AccountLogs + remote_accounts cache.
    from_view = Protocol.federated_workspace_view_participating_servers(view)

    from_cache =
      if member_ids == [] do
        []
      else
        from(r in "remote_accounts",
          where: r.account_id in ^member_ids,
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

    # Prune peers that no longer have any active member in the workspace.
    if active_remote_peers == [] do
      from(p in "workspace_federation_peers", where: p.workspace == ^workspace)
      |> Repo.delete_all()
    else
      from(p in "workspace_federation_peers",
        where: p.workspace == ^workspace and p.server_name not in ^active_remote_peers
      )
      |> Repo.delete_all()
    end

    # Check if this server still hosts any local active member.
    local_member_exists? =
      member_ids != [] and
        from(u in Refmd.Accounts.User,
          where: u.account_id in ^member_ids and is_nil(u.disabled_at),
          select: 1,
          limit: 1
        )
        |> Repo.exists?()

    if not local_member_exists? and not state.deleted and active_remote_peers != [] do
      handle_last_local_member_left(workspace, recently_affected_accounts)
    end

    :ok
  end

  defp handle_last_local_member_left(workspace, affected_accounts) do
    local_removed =
      if affected_accounts == [] do
        []
      else
        from(u in Refmd.Accounts.User,
          where: u.account_id in ^affected_accounts,
          select: u.account_id
        )
        |> Repo.all()
      end

    # Store 30-day removal proofs for offline local devices before hard-deleting objects.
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

    if auth_entries != [] and local_removed != [] do
      entries_batch =
        auth_entries
        |> Enum.map(fn {pos, stored, type, bytes, _} ->
          {pos, Objects.to_unix_ms(stored), type, bytes}
        end)
        |> Codec.encode_batch(true)

      account_ids =
        auth_entries
        |> Enum.flat_map(fn {_, _, _, _, ids} -> ids || [] end)
        |> Enum.uniq()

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

    # Hard-delete workspace objects, peers, and cached ScopeServer state so a
    # future re-join starts cleanly without soft-deleted digest collisions.
    from(p in "workspace_federation_peers", where: p.workspace == ^workspace)
    |> Repo.delete_all()

    Refmd.Sync.Retention.purge_workspace(workspace)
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
  Validates and applies the invitee's `AcceptInvite` entry, registers the
  joining homeserver as a peer, and returns the workspace's full state +
  account logs + peer list so the joining homeserver can initialize its replica.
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
         {:ok, records} <- decode_b64_list(records_b64),
         {:ok, %{workspace: ^workspace, operation: "accept_invite"}} <-
           Protocol.authorization_entry_v2_info(entry_bytes),
         :ok <- Accounts.ingest_account_records(account, records, origin_server),
         submission =
           Codec.encode_submission([{ObjectType.authorization_entry_v2(), entry_bytes}]),
         {:ok, _positions} <-
           Scopes.submit_federated(:workspace, workspace, submission, account, origin_server) do
      Accounts.upsert_remote_account(account, origin_server)
      register_peer(workspace, origin_server)
      export_state(workspace)
    else
      {:error, %{reason: reason}} -> {:error, reason}
      {:error, reason} -> {:error, reason}
      _ -> {:error, :invalid}
    end
  end

  def handle_join(_origin, _workspace, _params), do: {:error, :invalid}

  @doc "Imports initial workspace state returned from `POST /workspaces/:ws/join`."
  @spec import_join_state(binary(), String.t(), map()) :: :ok | {:error, term()}
  def import_join_state(<<_::128>> = workspace, origin_server, %{
        "accounts" => accounts_list,
        "objects" => objects_list,
        "peers" => peers_list
      })
      when is_list(accounts_list) and is_list(objects_list) and is_list(peers_list) do
    with :ok <- import_accounts_payload(accounts_list, origin_server),
         {:ok, decoded_objects} <- decode_typed_objects(objects_list),
         :ok <- apply_imported_objects(workspace, decoded_objects, origin_server) do
      register_peer(workspace, origin_server)

      Enum.each(peers_list, fn peer ->
        if is_binary(peer) and peer != Config.server_name() do
          register_peer(workspace, peer)
        end
      end)

      :ok
    end
  end

  def import_join_state(_workspace, _origin, _payload), do: {:error, :invalid_join_state}

  ## Full-mesh Transaction Receive & Backfill

  @doc """
  Processes an inbound `PUT /_refmd/federation/v1/transactions/:txn_id`.

  1. Applies `account_records` first (priority lane) for any known principal.
  2. Verifies `origin_server` is an authorized peer of `workspace` before
     admitting any workspace objects.
  3. Applies objects idempotently via `Scopes.submit_federated/5`.
  4. If any object is rejected with `:pending` (missing causal parents),
     schedules bounded causal backfill from `origin_server`.
  """
  @spec receive_transaction(String.t(), String.t(), map()) :: {:ok, map()} | {:error, atom()}
  def receive_transaction(origin_server, _txn_id, payload) when is_map(payload) do
    acct_records = Map.get(payload, "account_records", [])

    with :ok <- import_accounts_payload(acct_records, origin_server) do
      case Map.get(payload, "workspace") do
        nil ->
          {:ok, %{accepted: 0, pending: 0}}

        ws_b64 when is_binary(ws_b64) ->
          with {:ok, <<_::128>> = workspace} <- Base.url_decode64(ws_b64, padding: false),
               true <- authorized_peer?(workspace, origin_server),
               {:ok, objects} <- decode_typed_objects(Map.get(payload, "objects", [])) do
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
  end

  def receive_transaction(_origin, _txn_id, _payload), do: {:error, :invalid}

  defp apply_transaction_objects(_workspace, [], _origin), do: {:ok, %{accepted: 0, pending: 0}}

  defp apply_transaction_objects(workspace, objects, origin_server) do
    {accepted, pending} =
      Enum.reduce(objects, {0, 0}, fn {type, bytes}, {acc_ok, acc_pending} ->
        submission = Codec.encode_submission([{type, bytes}])

        case Scopes.submit_federated(:workspace, workspace, submission, nil, origin_server) do
          {:ok, _positions} ->
            {acc_ok + 1, acc_pending}

          {:error, %{reason: :pending}} ->
            {acc_ok, acc_pending + 1}

          {:error, _other} ->
            {acc_ok, acc_pending}
        end
      end)

    if pending > 0 do
      Task.start(fn -> backfill_from_peer(workspace, origin_server) end)
    end

    {:ok, %{accepted: accepted, pending: pending}}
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

        objects =
          from(o in "objects",
            where:
              o.scope_kind == "workspace" and o.scope_id == ^workspace and is_nil(o.deleted_at),
            order_by: o.position,
            limit: 1000,
            select: {o.object_type, o.bytes}
          )
          |> Repo.all()
          |> Enum.map(fn {type, bytes} ->
            %{"type" => type, "bytes" => Base.encode64(bytes)}
          end)

        {:ok,
         %{
           "workspace" => Base.url_encode64(workspace, padding: false),
           "is_v2" => state.is_v2,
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
  `POST /_refmd/federation/v1/workspaces/:workspace/missing`.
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
         :ok <- import_accounts_payload(accts, peer_server),
         {:ok, decoded} <- decode_typed_objects(objs) do
      apply_imported_objects(workspace, decoded, peer_server)
    else
      _ -> {:error, :backfill_failed}
    end
  end

  @doc """
  On-demand S2S attachment chunk fetch from participating peer servers with
  local cache population (`design_spec.md` §3.4).
  """
  @spec fetch_remote_chunk(binary(), binary(), non_neg_integer()) ::
          {:ok, binary()} | {:error, :not_found}
  def fetch_remote_chunk(<<_::128>> = workspace, <<_::128>> = attachment, index)
      when is_integer(index) and index >= 0 do
    if not Config.enabled?() do
      {:error, :not_found}
    else
      ws_b64 = Base.url_encode64(workspace, padding: false)
      att_b64 = Base.url_encode64(attachment, padding: false)
      path = "/_refmd/federation/v1/workspaces/#{ws_b64}/attachments/#{att_b64}/chunks/#{index}"

      list_peers(workspace)
      |> Enum.find_value({:error, :not_found}, fn peer ->
        case HttpClient.signed_request(:get, peer, path, nil,
               deadline_ms: 10_000,
               body_limit: Attachments.max_chunk() + 1024
             ) do
          {:ok, %{status: 200, body: data}}
          when is_binary(data) and byte_size(data) > 0 and byte_size(data) <= 1_049_600 ->
            _ = Attachments.cache_federated_chunk(workspace, attachment, index, data)
            {:ok, data}

          _ ->
            nil
        end
      end)
    end
  end

  ## Helpers

  defp import_accounts_payload(list, origin_server) when is_list(list) do
    Enum.reduce_while(list, :ok, fn item, :ok ->
      with %{"account" => acct_b64, "records" => recs_b64} <- item,
           {:ok, <<_::128>> = account} <- Base.url_decode64(acct_b64, padding: false),
           {:ok, records} <- decode_b64_list(recs_b64),
           :ok <- Accounts.ingest_account_records(account, records, origin_server) do
        hs = Map.get(item, "home_server")

        if is_binary(hs) and hs != Config.server_name() and Protocol.validate_server_name(hs) do
          Accounts.upsert_remote_account(account, hs)
        end

        {:cont, :ok}
      else
        _ -> {:halt, {:error, :invalid_account_records}}
      end
    end)
  end

  defp import_accounts_payload(_, _), do: {:error, :invalid_account_records}

  defp decode_typed_objects(list) when is_list(list) and length(list) <= @max_txn_objects * 5 do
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

  defp decode_typed_objects(_), do: {:error, :too_many_objects}

  defp apply_imported_objects(_workspace, [], _origin), do: :ok

  defp apply_imported_objects(workspace, objects, origin_server) do
    Enum.reduce_while(objects, :ok, fn {type, bytes}, :ok ->
      submission = Codec.encode_submission([{type, bytes}])

      case Scopes.submit_federated(:workspace, workspace, submission, nil, origin_server) do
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
