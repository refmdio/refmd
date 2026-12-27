defmodule Refmd.Federation.Accounts do
  @moduledoc """
  Federated handle (`@localpart:server_name`) management and remote account
  resolution/log synchronization.

  - Local users opt in to claiming a unique `handle` (localpart) on their
    homeserver.
  - Resolving a remote handle performs a bounded, rate-limited S2S lookup,
    cryptographically verifies the returned `AccountLog` records via
    `Refmd.Sync.Scopes.submit_federated/5`, and caches the verified remote
    account routing row in `remote_accounts` (never overwriting local users).
  - Incremental `AccountRecord` ingestion filters by embedded sequence number
    (`Refmd.Protocol.account_record_kind/1`) so `DeviceRevocation` / `Authority`
    slices are never silently dropped.
  """

  import Ecto.Query

  alias Refmd.Accounts.User
  alias Refmd.Federation.{Config, HttpClient}
  alias Refmd.Federation.Codec, as: FedCodec
  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.{Codec, ObjectType, Objects, Scopes}

  require ObjectType

  @resolve_rate_limit {60_000, 10}
  @resolve_deadline_ms 4_000
  @max_export_records 256

  @doc "Claims or updates the local handle (`localpart`) for `user`."
  @spec claim_handle(User.t(), String.t()) ::
          {:ok, %{handle: String.t(), full_handle: String.t()}}
          | {:error, :invalid | :taken | :no_account}
  def claim_handle(%User{account_id: nil}, _localpart), do: {:error, :no_account}

  def claim_handle(%User{} = user, raw_localpart) when is_binary(raw_localpart) do
    localpart = raw_localpart |> String.trim() |> String.trim_leading("@") |> String.downcase()
    server = Config.server_name()

    case Protocol.validate_federated_handle("@#{localpart}:#{server}") do
      {:ok, canonical_local, canonical_server} ->
        user
        |> User.handle_changeset(canonical_local)
        |> Repo.update()
        |> case do
          {:ok, _updated} ->
            {:ok,
             %{
               handle: canonical_local,
               full_handle: "@#{canonical_local}:#{canonical_server}"
             }}

          {:error, %Ecto.Changeset{errors: errors}} ->
            if Keyword.has_key?(errors, :handle), do: {:error, :taken}, else: {:error, :invalid}
        end

      {:error, :invalid} ->
        {:error, :invalid}
    end
  end

  def claim_handle(_user, _localpart), do: {:error, :invalid}

  @doc """
  Checks whether `raw_localpart` is valid and unused by any other user on this
  server. Permitted for authenticated users even before their account is bound,
  so initial setup can give live availability feedback.
  """
  @spec check_handle_available(User.t(), String.t()) ::
          {:ok, %{available: boolean(), handle: String.t(), full_handle: String.t()}}
          | {:error, :invalid}
  def check_handle_available(%User{id: user_id}, raw_localpart) when is_binary(raw_localpart) do
    localpart = raw_localpart |> String.trim() |> String.trim_leading("@") |> String.downcase()
    server = Config.server_name()

    case Protocol.validate_federated_handle("@#{localpart}:#{server}") do
      {:ok, canonical_local, canonical_server} ->
        taken? =
          Repo.exists?(
            from(u in User,
              where: fragment("? = ?::citext", u.handle, ^canonical_local) and u.id != ^user_id
            )
          )

        {:ok,
         %{
           available: not taken?,
           handle: canonical_local,
           full_handle: "@#{canonical_local}:#{canonical_server}"
         }}

      {:error, :invalid} ->
        {:error, :invalid}
    end
  end

  def check_handle_available(_user, _localpart), do: {:error, :invalid}

  @doc "Looks up a confirmed local user by `localpart` (case-insensitive)."
  @spec get_local_user_by_handle(String.t()) :: {:ok, User.t()} | {:error, :not_found}
  def get_local_user_by_handle(localpart) when is_binary(localpart) do
    case Repo.one(
           from(u in User,
             where:
               fragment("? = ?::citext", u.handle, ^localpart) and
                 not is_nil(u.account_id) and
                 not is_nil(u.confirmed_at) and
                 is_nil(u.disabled_at)
           )
         ) do
      %User{} = user -> {:ok, user}
      nil -> {:error, :not_found}
    end
  end

  def get_local_user_by_handle(_), do: {:error, :not_found}

  @doc "Whether `account` belongs to a local user on this homeserver."
  @spec local_account?(binary()) :: boolean()
  defdelegate local_account?(account), to: Refmd.Accounts

  @doc """
  Whether `origin` is permitted to read `account`'s cached `AccountRecord`s:
  always true for local accounts; for remote accounts only when `origin` shares
  a federated workspace with `account`.
  """
  @spec records_visible_to_peer?(binary(), String.t()) :: boolean()
  def records_visible_to_peer?(<<_::128>> = account, origin) when is_binary(origin) do
    if local_account?(account) do
      true
    else
      from(o in "objects",
        join: p in "workspace_federation_peers",
        on: p.workspace == o.scope_id and p.server_name == ^origin,
        where:
          o.scope_kind == "workspace" and o.object_type in [16, 32] and
            fragment("? @> ?", o.account_ids, type(^[account], {:array, :binary})),
        select: 1,
        limit: 1
      )
      |> Repo.exists?()
    end
  end

  def records_visible_to_peer?(_, _), do: false

  @doc """
  Resolves a canonical `@localpart:server_name` handle, either locally or via
  signed S2S request to `server_name`.
  """
  @spec resolve_handle(String.t(), binary() | nil) ::
          {:ok, %{account: binary(), handle: String.t(), home_server: String.t(), log: binary()}}
          | {:error, :invalid | :not_found | :rate_limited | :forbidden | :remote_error}
  def resolve_handle(raw_handle, caller_id \\ nil) when is_binary(raw_handle) do
    with {:ok, localpart, server_name} <- Protocol.validate_federated_handle(raw_handle) do
      canonical = "@#{localpart}:#{server_name}"

      if server_name == Config.server_name() do
        resolve_local_handle(localpart, server_name, canonical)
      else
        resolve_remote_handle(canonical, server_name, caller_id)
      end
    else
      _ -> {:error, :invalid}
    end
  end

  defp resolve_local_handle(localpart, server_name, canonical) do
    case get_local_user_by_handle(localpart) do
      {:ok, %User{account_id: <<_::128>> = account}} ->
        {:ok,
         %{
           account: account,
           handle: canonical,
           home_server: server_name,
           log: Objects.account_log_batch(account)
         }}

      _ ->
        {:error, :not_found}
    end
  end

  defp resolve_remote_handle(canonical, server_name, caller_id) do
    with :ok <- check_remote_resolve_rate(caller_id, server_name),
         true <- Config.enabled?() and Config.peer_allowed?(server_name) do
      query = URI.encode_query(%{"handle" => canonical})
      path = "/_refmd/federation/v1/accounts/resolve?#{query}"

      case HttpClient.signed_request(:get, server_name, path, nil,
             deadline_ms: @resolve_deadline_ms,
             body_limit: 512 * 1024
           ) do
        {:ok, %{status: 200, body: body}} ->
          ingest_resolved_account(body, canonical, server_name)

        {:ok, %{status: 404}} ->
          {:error, :not_found}

        _ ->
          {:error, :remote_error}
      end
    else
      false -> {:error, :forbidden}
      {:error, _} = err -> err
    end
  end

  defp ingest_resolved_account(body, expected_handle, server_name) do
    with {:ok, %{"account" => account_b64, "records" => records_b64}}
         when is_binary(account_b64) and is_list(records_b64) <- JSON.decode(body),
         {:ok, <<_::128>> = account} <- Base.url_decode64(account_b64, padding: false),
         false <- local_account?(account),
         {:ok, decoded_records} <-
           FedCodec.decode_b64_list(records_b64, max: @max_export_records, non_empty: true),
         true <- decoded_records != [],
         :ok <- ingest_account_records(account, decoded_records, server_name) do
      # Only record server_name when this remote server itself answered our
      # authenticated handle lookup (and verified AccountLog does not disagree).
      verified_hs =
        case Scopes.view(:account, account) do
          {:ok, view} when view != nil -> Protocol.account_view_home_server(view) || server_name
          _ -> server_name
        end

      if verified_hs == server_name do
        _ = upsert_remote_account(account, server_name, expected_handle)
      end

      {:ok,
       %{
         account: account,
         handle: expected_handle,
         home_server: verified_hs,
         log: Objects.account_log_batch(account)
       }}
    else
      _ -> {:error, :remote_error}
    end
  end

  @doc """
  Cryptographically verifies and persists `AccountRecord` binaries for `account`,
  filtering by embedded sequence number (`seq >= existing_count`) so both full
  logs and incremental slices (e.g. a newly published `DeviceRevocation`) are
  applied cleanly without dropping records.
  """
  @spec ingest_account_records(binary(), [binary()], String.t() | nil) :: :ok | {:error, term()}
  def ingest_account_records(<<_::128>>, [], _origin_server), do: :ok

  def ingest_account_records(<<_::128>> = account, records, origin_server)
      when is_list(records) do
    existing_count = Objects.account_record_count(account)

    classified =
      Enum.reduce_while(records, {:ok, []}, fn rec, {:ok, acc} ->
        case Protocol.account_record_kind(rec) do
          {_kind, seq} when seq >= existing_count ->
            {:cont, {:ok, [{seq, rec} | acc]}}

          {_kind, _seq} ->
            {:cont, {:ok, acc}}

          nil ->
            {:halt, {:error, :invalid_record}}
        end
      end)

    case classified do
      {:error, _} = err ->
        err

      {:ok, []} ->
        :ok

      {:ok, fresh} ->
        ordered =
          fresh
          |> Enum.sort_by(&elem(&1, 0))
          |> Enum.uniq_by(&elem(&1, 0))
          |> Enum.map(fn {_seq, rec} -> {ObjectType.account_record(), rec} end)

        submission = Codec.encode_submission(ordered)

        case Scopes.submit_federated(:account, account, submission, account, origin_server) do
          {:ok, _positions} -> :ok
          {:error, reason} -> {:error, reason}
        end
    end
  end

  @doc """
  Records or refreshes the remote account routing hint in `remote_accounts`.
  Refuses to overwrite or spoof local user accounts.
  """
  @spec upsert_remote_account(binary(), String.t(), String.t() | nil) ::
          :ok | {:error, :local_account}
  def upsert_remote_account(<<_::128>> = account, home_server, handle \\ nil) do
    hs = String.downcase(String.trim(home_server))

    cond do
      local_account?(account) ->
        {:error, :local_account}

      hs == Config.server_name() or not Protocol.validate_server_name(hs) ->
        {:error, :local_account}

      true ->
        now = DateTime.utc_now()

        Repo.insert_all(
          "remote_accounts",
          [
            %{
              account_id: account,
              home_server: hs,
              handle: handle,
              last_fetched_at: now,
              inserted_at: now,
              updated_at: now
            }
          ],
          on_conflict: {:replace, [:home_server, :handle, :last_fetched_at, :updated_at]},
          conflict_target: [:account_id]
        )

        :ok
    end
  end

  @doc "Returns the cached remote home server for `account`, if any (nil for local accounts)."
  @spec remote_home_server(binary()) :: String.t() | nil
  def remote_home_server(<<_::128>> = account) do
    if local_account?(account) do
      nil
    else
      Repo.one(
        from(r in "remote_accounts",
          where: r.account_id == ^account,
          select: r.home_server
        )
      )
    end
  end

  @doc "Batch-fetches cached remote home servers for non-local accounts in `account_ids`."
  @spec remote_home_servers([binary()]) :: %{optional(binary()) => String.t()}
  def remote_home_servers([]), do: %{}

  def remote_home_servers(account_ids) when is_list(account_ids) do
    local_ids = Refmd.Accounts.local_account_ids(account_ids)

    remote_candidates =
      account_ids
      |> Enum.filter(
        &(is_binary(&1) and byte_size(&1) == 16 and not MapSet.member?(local_ids, &1))
      )
      |> Enum.uniq()

    if remote_candidates == [] do
      %{}
    else
      from(r in "remote_accounts",
        where: r.account_id in ^remote_candidates,
        select: {r.account_id, r.home_server}
      )
      |> Repo.all()
      |> Map.new()
    end
  end

  @doc "Returns up to 256 base64-encoded `AccountRecord` binaries for `account` from offset `from`."
  @spec export_account_records_b64(binary(), non_neg_integer()) :: [String.t()]
  def export_account_records_b64(<<_::128>> = account, from \\ 0) do
    account
    |> Objects.account_records(from)
    |> Enum.take(@max_export_records)
    |> Enum.map(fn {_pos, _stored, _type, bytes} -> Base.encode64(bytes) end)
  end

  @doc "Batch-exports up to 256 base64-encoded `AccountRecord` binaries per account in one query."
  @spec export_accounts_records_b64([binary()]) :: %{optional(binary()) => [String.t()]}
  def export_accounts_records_b64([]), do: %{}

  def export_accounts_records_b64(account_ids) when is_list(account_ids) do
    account_ids
    |> Objects.accounts_records_map()
    |> Map.new(fn {acct, records} ->
      b64s =
        records
        |> Enum.take(@max_export_records)
        |> Enum.map(fn {_pos, _stored, _type, bytes} -> Base.encode64(bytes) end)

      {acct, b64s}
    end)
  end

  defp check_remote_resolve_rate(nil, _server), do: :ok

  defp check_remote_resolve_rate(caller_id, server_name) do
    {scale, limit} = @resolve_rate_limit
    key = "fed_resolve:#{caller_id}:#{server_name}"

    case Refmd.RateLimit.hit(key, scale, limit) do
      {:allow, _} -> :ok
      {:deny, _} -> {:error, :rate_limited}
    end
  end
end
