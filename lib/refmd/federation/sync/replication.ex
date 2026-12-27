defmodule Refmd.Federation.Sync.Replication do
  @moduledoc """
  Stage-2 join handshake, inbound S2S transaction ingestion, workspace state
  export, and bounded causal DAG backfill.
  """

  alias Refmd.Federation.{Accounts, Config, HttpClient}
  alias Refmd.Federation.Sync.Peers
  alias Refmd.Protocol
  alias Refmd.Sync.{Codec, ObjectType, Objects, Scopes}

  require ObjectType

  @max_txn_objects 200
  @max_join_objects 1_000
  @max_state_pages 64
  @import_batch_objects 100
  @max_account_records_items 64
  @max_backfill_limit 200
  @max_backfill_pages 32
  @max_backfill_bytes 8 * 1024 * 1024
  @backfill_cooldown_ms 10_000
  @cooldown_table :refmd_federation_cooldowns

  ## Stage 2 Join (Receiver side & Importer side)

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
         {:ok, records} <- Refmd.Federation.Codec.decode_b64_list(records_b64),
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
         false <- Objects.entry_hash_exists?(workspace, entry_hash),
         :ok <- Accounts.ingest_account_records(account, records, origin_server),
         :ok <- verify_account_origin(account, origin_server),
         submission =
           Codec.encode_submission([{ObjectType.authorization_entry_v2(), entry_bytes}]),
         {:ok, _positions} <-
           Scopes.submit_federated(:workspace, workspace, submission, account, origin_server) do
      _ = Accounts.upsert_remote_account(account, origin_server)
      Peers.register_peer(workspace, origin_server)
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
      allowed_peers =
        Enum.filter(peers_list, fn peer ->
          is_binary(peer) and peer != Config.server_name() and Config.peer_allowed?(peer)
        end)

      Peers.register_peers(workspace, [origin_server | allowed_peers])

      if Map.get(payload, "truncated") == true do
        case Map.get(payload, "next_after") do
          next_after when is_integer(next_after) and next_after > 0 ->
            fetch_remaining_join_state(workspace, origin_server, next_after, 0)

          _ ->
            {:error, :invalid_join_state}
        end
      else
        :ok
      end
    end
  end

  def import_join_state(_workspace, _origin, _payload), do: {:error, :invalid_join_state}

  defp fetch_remaining_join_state(workspace, origin_server, _cursor, page)
       when page >= @max_state_pages do
    schedule_backfill(workspace, origin_server)
    {:error, :state_truncated}
  end

  defp fetch_remaining_join_state(workspace, origin_server, cursor, page) do
    ws_b64 = Base.url_encode64(workspace, padding: false)
    path = "/_refmd/federation/v1/workspaces/#{ws_b64}/state?after=#{cursor}"

    with {:ok, %{status: 200, body: body}} <-
           HttpClient.signed_request(:get, origin_server, path, nil,
             deadline_ms: 10_000,
             body_limit: @max_backfill_bytes
           ),
         {:ok, %{"objects" => objects_list} = page_payload} when is_list(objects_list) <-
           JSON.decode(body),
         accounts_list = Map.get(page_payload, "accounts", []),
         :ok <- import_accounts_payload(accounts_list, origin_server, :join),
         {:ok, decoded_objects} <- decode_typed_objects(objects_list, @max_join_objects * 2),
         :ok <- apply_imported_objects(workspace, decoded_objects, origin_server, importing: true) do
      case {Map.get(page_payload, "truncated"), Map.get(page_payload, "next_after")} do
        {true, next_after} when is_integer(next_after) and next_after > cursor ->
          fetch_remaining_join_state(workspace, origin_server, next_after, page + 1)

        {true, _} ->
          {:error, :invalid_join_state}

        _ ->
          :ok
      end
    else
      _ -> {:error, :state_fetch_failed}
    end
  end

  ## Full-mesh Transaction Receive & Backfill

  @spec receive_transaction(String.t(), String.t(), map()) :: {:ok, map()} | {:error, atom()}
  def receive_transaction(origin_server, _txn_id, payload) when is_map(payload) do
    acct_records = Map.get(payload, "account_records", [])

    case Map.get(payload, "workspace") do
      nil ->
        with :ok <- import_accounts_payload(acct_records, origin_server, :priority_only) do
          {:ok, %{accepted: 0, pending: 0}}
        end

      ws_b64 when is_binary(ws_b64) ->
        with {:ok, <<_::128>> = workspace} <- Base.url_decode64(ws_b64, padding: false),
             {:ok, joining?} <- authorize_transaction_peer(workspace, origin_server),
             :ok <- import_accounts_payload(acct_records, origin_server, {:workspace, workspace}),
             {:ok, objects} <-
               decode_typed_objects(Map.get(payload, "objects", []), @max_txn_objects) do
          apply_transaction_objects(workspace, objects, origin_server, joining?)
        else
          {:error, reason} -> {:error, reason}
          _ -> {:error, :invalid}
        end

      _ ->
        {:error, :invalid}
    end
  end

  def receive_transaction(_origin, _txn_id, _payload), do: {:error, :invalid}

  defp authorize_transaction_peer(workspace, origin_server) do
    joining? = Peers.pending_join?(workspace, origin_server)

    cond do
      Peers.authorized_peer?(workspace, origin_server) -> {:ok, joining?}
      joining? -> {:error, :retry_later}
      true -> {:error, :forbidden}
    end
  end

  defp apply_transaction_objects(_workspace, [], _origin, _joining?),
    do: {:ok, %{accepted: 0, pending: 0}}

  defp apply_transaction_objects(workspace, objects, origin_server, joining?) do
    {accepted, pending_dag, retry_n, perm_error} =
      objects
      |> Enum.chunk_every(50)
      |> Enum.reduce({0, 0, 0, nil}, fn chunk, {acc_ok, acc_dag, acc_retry, acc_err} ->
        submission = Codec.encode_submission(chunk)

        case Scopes.submit_federated(:workspace, workspace, submission, nil, origin_server) do
          {:ok, _positions} ->
            {acc_ok + length(chunk), acc_dag, acc_retry, acc_err}

          {:error, _} ->
            Enum.reduce(
              chunk,
              {acc_ok, acc_dag, acc_retry, acc_err},
              fn {type, bytes}, {ok_n, dag_n, retry_count, err_acc} ->
                sub = Codec.encode_submission([{type, bytes}])

                case Scopes.submit_federated(:workspace, workspace, sub, nil, origin_server) do
                  {:ok, _} ->
                    {ok_n + 1, dag_n, retry_count, err_acc}

                  {:error, %{reason: :duplicate}} ->
                    {ok_n + 1, dag_n, retry_count, err_acc}

                  {:error, %{reason: :pending}}
                  when type == ObjectType.authorization_entry_v2() ->
                    {ok_n, dag_n + 1, retry_count, err_acc}

                  {:error, %{reason: :pending}} ->
                    {ok_n, dag_n, retry_count + 1, err_acc}

                  {:error, %{reason: :quota}} ->
                    {ok_n, dag_n, retry_count + 1, err_acc}

                  {:error, %{reason: :forbidden}} when joining? or dag_n > 0 ->
                    {ok_n, dag_n, retry_count + 1, err_acc}

                  {:error, %{reason: reason}} ->
                    {ok_n, dag_n, retry_count, err_acc || normalize_txn_error(reason)}

                  {:error, _} ->
                    {ok_n, dag_n, retry_count + 1, err_acc}
                end
              end
            )
        end
      end)

    if pending_dag + retry_n > 0 do
      schedule_backfill(workspace, origin_server)
    end

    cond do
      pending_dag > 0 or retry_n > 0 ->
        {:error, :retry_later}

      perm_error != nil ->
        {:error, perm_error}

      true ->
        {:ok, %{accepted: accepted, pending: 0}}
    end
  end

  defp normalize_txn_error(:forbidden), do: :forbidden
  defp normalize_txn_error(_), do: :invalid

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

  @spec export_state(binary(), keyword()) :: {:ok, map()} | {:error, :not_found}
  def export_state(<<_::128>> = workspace, opts \\ []) do
    after_pos = max(Keyword.get(opts, :after, 0), 0)
    limit = min(max(Keyword.get(opts, :limit, @max_join_objects), 1), @max_join_objects)

    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        state = Protocol.federated_workspace_view_state(view)
        heads = Enum.map(state.heads, &Base.encode64/1)
        peers = Enum.uniq([Config.server_name() | Peers.list_peers(workspace)])
        principal_ids = Objects.workspace_principals(workspace)

        accounts = export_accounts(principal_ids)

        rows = Objects.workspace_export_page(workspace, after_pos, limit)
        page_rows = Enum.take(rows, limit)
        truncated? = length(rows) > limit

        next_after =
          if truncated? and page_rows != [] do
            page_rows |> List.last() |> elem(0)
          else
            nil
          end

        objects =
          Enum.map(page_rows, fn {_pos, type, bytes} ->
            %{"type" => type, "bytes" => Base.encode64(bytes)}
          end)

        {:ok,
         %{
           "workspace" => Base.url_encode64(workspace, padding: false),
           "is_v2" => state.is_v2,
           "truncated" => truncated?,
           "next_after" => next_after,
           "heads" => heads,
           "peers" => peers,
           "accounts" => accounts,
           "objects" => objects
         }}

      _ ->
        {:error, :not_found}
    end
  end

  @spec export_missing(binary(), [binary()], pos_integer()) :: {:ok, map()} | {:error, :not_found}
  def export_missing(<<_::128>> = workspace, known_heads, limit) do
    capped_limit = min(max(limit, 1), @max_backfill_limit)

    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        missing_hashes =
          Protocol.federated_workspace_view_missing_entries(view, known_heads, capped_limit)

        {objects, accts_set, halted?} = collect_missing_entries(workspace, missing_hashes)
        accounts = accts_set |> MapSet.to_list() |> export_accounts()
        truncated? = halted? or length(missing_hashes) >= capped_limit

        {:ok, %{"objects" => objects, "accounts" => accounts, "truncated" => truncated?}}

      _ ->
        {:error, :not_found}
    end
  end

  defp collect_missing_entries(_workspace, []), do: {[], MapSet.new(), false}

  defp collect_missing_entries(workspace, missing_hashes) do
    by_hash = Objects.workspace_entries_by_hashes(workspace, missing_hashes)

    {objs, _bytes, accts_set, halted?} =
      Enum.reduce_while(missing_hashes, {[], 0, MapSet.new(), false}, fn hash,
                                                                         {acc, bytes_so_far,
                                                                          accts_acc, _halted} ->
        case Map.get(by_hash, hash) do
          {type, bytes, accts}
          when bytes_so_far + byte_size(bytes) <= @max_backfill_bytes ->
            entry = %{
              "type" => type,
              "bytes" => Base.encode64(bytes),
              "entry_hash" => Base.encode64(hash)
            }

            {:cont,
             {[entry | acc], bytes_so_far + byte_size(bytes),
              MapSet.union(accts_acc, MapSet.new(accts || [])), false}}

          _ ->
            {:halt, {acc, bytes_so_far, accts_acc, true}}
        end
      end)

    {Enum.reverse(objs), accts_set, halted?}
  end

  defp export_accounts([]), do: []

  defp export_accounts(account_ids) do
    records_by_account = Accounts.export_accounts_records_b64(account_ids)
    remote_servers = Accounts.remote_home_servers(account_ids)
    self_server = Config.server_name()

    Enum.map(account_ids, fn id ->
      %{
        "account" => Base.url_encode64(id, padding: false),
        "home_server" => account_home_server(id, remote_servers, self_server),
        "records" => Map.get(records_by_account, id, [])
      }
    end)
  end

  @spec backfill_from_peer(binary(), String.t()) :: :ok | {:error, term()}
  def backfill_from_peer(<<_::128>> = workspace, peer_server) when is_binary(peer_server) do
    do_backfill_pages(workspace, peer_server, 0, false)
  end

  defp do_backfill_pages(workspace, _peer_server, page, any_auth?)
       when page >= @max_backfill_pages do
    reconcile_after_backfill(workspace, any_auth?)
    {:error, :backfill_incomplete}
  end

  defp do_backfill_pages(workspace, peer_server, page, any_auth?) do
    with {:ok, view} when view != nil <- Scopes.view(:workspace, workspace),
         heads = Protocol.federated_workspace_view_state(view).heads,
         ws_b64 = Base.url_encode64(workspace, padding: false),
         path = "/_refmd/federation/v1/workspaces/#{ws_b64}/missing",
         payload =
           JSON.encode!(%{
             "known_heads" => Enum.map(heads, &Base.encode64/1),
             "limit" => @max_backfill_limit
           }),
         {:ok, %{status: 200, body: body}} <-
           HttpClient.signed_request(:post, peer_server, path, payload,
             deadline_ms: 10_000,
             body_limit: @max_backfill_bytes
           ),
         {:ok, %{"objects" => objs, "accounts" => accts} = resp} <- JSON.decode(body),
         :ok <- import_accounts_payload(accts, peer_server, {:workspace, workspace}),
         {:ok, decoded} <- decode_typed_objects(objs, @max_backfill_limit),
         :ok <- apply_imported_objects(workspace, decoded, peer_server, importing: true) do
      auth_types = ObjectType.authorization_types()
      next_any_auth? = any_auth? or Enum.any?(decoded, fn {type, _} -> type in auth_types end)
      truncated? = Map.get(resp, "truncated")

      if decoded == [] do
        reconcile_after_backfill(workspace, next_any_auth?)
        if truncated? == true, do: {:error, :backfill_incomplete}, else: :ok
      else
        case Scopes.view(:workspace, workspace) do
          {:ok, updated_view} when updated_view != nil ->
            new_heads = Protocol.federated_workspace_view_state(updated_view).heads

            cond do
              MapSet.new(new_heads) == MapSet.new(heads) ->
                reconcile_after_backfill(workspace, next_any_auth?)
                if truncated? == true, do: {:error, :backfill_incomplete}, else: :ok

              truncated? == false ->
                reconcile_after_backfill(workspace, next_any_auth?)
                :ok

              true ->
                do_backfill_pages(workspace, peer_server, page + 1, next_any_auth?)
            end

          _ ->
            reconcile_after_backfill(workspace, next_any_auth?)
            if truncated? == true, do: {:error, :backfill_incomplete}, else: :ok
        end
      end
    else
      _ ->
        reconcile_after_backfill(workspace, any_auth?)
        {:error, :backfill_failed}
    end
  end

  defp reconcile_after_backfill(_workspace, false), do: :ok

  defp reconcile_after_backfill(workspace, true) do
    with {:ok, updated_view} when updated_view != nil <- Scopes.view(:workspace, workspace) do
      Peers.reconcile_peers_and_leave(workspace, updated_view, importing: true)
    end

    :ok
  end

  ## Account records import (strictly verified — NEVER trusts untrusted JSON home_server)

  defp import_accounts_payload(list, origin_server, context)
       when is_list(list) and length(list) <= @max_account_records_items do
    Enum.reduce_while(list, :ok, fn item, :ok ->
      with %{"account" => acct_b64, "records" => recs_b64} <- item,
           {:ok, <<_::128>> = account} <- Base.url_decode64(acct_b64, padding: false),
           {:ok, records} <- Refmd.Federation.Codec.decode_b64_list(recs_b64),
           :ok <- check_account_import_allowed(account, origin_server, context),
           :ok <- Accounts.ingest_account_records(account, records, origin_server) do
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
    objects
    |> Enum.chunk_every(@import_batch_objects)
    |> Enum.reduce_while(:ok, fn chunk, :ok ->
      submission = Codec.encode_submission(chunk)

      case Scopes.submit_federated(:workspace, workspace, submission, nil, origin_server, opts) do
        {:ok, _} ->
          {:cont, :ok}

        {:error, _} ->
          case apply_imported_objects_individually(workspace, chunk, origin_server, opts) do
            :ok -> {:cont, :ok}
            {:error, _} = err -> {:halt, err}
          end
      end
    end)
  end

  defp apply_imported_objects_individually(workspace, chunk, origin_server, opts) do
    Enum.reduce_while(chunk, :ok, fn {type, bytes}, :ok ->
      submission = Codec.encode_submission([{type, bytes}])

      case Scopes.submit_federated(:workspace, workspace, submission, nil, origin_server, opts) do
        {:ok, _} -> {:cont, :ok}
        {:error, %{reason: :duplicate}} -> {:cont, :ok}
        {:error, reason} -> {:halt, {:error, reason}}
      end
    end)
  end

  defp account_home_server(account, remote_servers, self_server) do
    case Scopes.view(:account, account) do
      {:ok, view} when view != nil ->
        Protocol.account_view_home_server(view) || Map.get(remote_servers, account) ||
          self_server

      _ ->
        Map.get(remote_servers, account) || self_server
    end
  end
end
