defmodule Refmd.Federation.ServerKeyStore do
  @moduledoc """
  Manages the local homeserver's ML-DSA-87 S2S signing keypair(s) and the
  TOFU-pinned cache of remote homeservers' verification keys.

  - Local seeds are encrypted at rest in `server_signing_keys` using AES-256-GCM
    with a key derived from the endpoint's `secret_key_base`.
  - Remote server keys are fetched from `GET /_refmd/key/v1/server`, verified
    cryptographically via `Protocol.server_key_document_verify/4` against any
    previously pinned key (TOFU rotation chain), and persisted in
    `federation_server_keys`.
  """

  use GenServer

  import Ecto.Query

  alias Refmd.Federation.{Config, HttpClient}
  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.Objects

  @ets_table :refmd_federation_keys
  # 6 days leaves 24h clock-skew headroom inside protocol MAX_SERVER_KEY_VALIDITY_MS (7 days).
  @key_ttl_ms 6 * 24 * 60 * 60 * 1000
  @old_key_retention_ms 48 * 60 * 60 * 1000
  @seed_aad "refmd.server_signing_key.v1"

  def start_link(opts \\ []) do
    GenServer.start_link(__MODULE__, opts, name: __MODULE__)
  end

  @impl true
  def init(_opts) do
    ensure_ets()
    {:ok, %{}}
  end

  @doc "Returns `{:ok, %{key_id, seed, public_key, valid_until_ms}}` for this homeserver."
  @spec local_active_key() :: {:ok, map()} | {:error, term()}
  def local_active_key do
    ensure_ets()
    server = Config.server_name()
    now_ms = Refmd.Clock.now_ms()

    case :ets.lookup(@ets_table, {:local_active, server}) do
      [{_, %{valid_until_ms: valid_until} = key}] when valid_until > now_ms + 60_000 ->
        {:ok, key}

      _ ->
        GenServer.call(__MODULE__, {:ensure_local_key, server}, 15_000)
    end
  end

  @doc "Returns the signed `ServerKeyDocument` binary for this homeserver."
  @spec local_key_document() :: {:ok, binary()} | {:error, term()}
  def local_key_document do
    ensure_ets()
    server = Config.server_name()
    now_ms = Refmd.Clock.now_ms()

    case :ets.lookup(@ets_table, {:local_doc, server}) do
      [{_, {doc, expires_ms}}] when expires_ms > now_ms + 60_000 ->
        {:ok, doc}

      _ ->
        GenServer.call(__MODULE__, {:build_local_doc, server}, 15_000)
    end
  end

  @doc """
  Rotates the local ML-DSA-87 signing key, keeping the previous key in
  `old_verify_keys` and attesting the new `ServerKeyDocument` with the old key
  so TOFU-pinned peers accept the rotation seamlessly.
  """
  @spec rotate_local_key() :: {:ok, map()} | {:error, term()}
  def rotate_local_key do
    ensure_ets()
    GenServer.call(__MODULE__, {:rotate_local_key, Config.server_name()}, 15_000)
  end

  @doc """
  Resolves and verifies the ML-DSA-87 public key for `(server_name, key_id)`.

  Checks ETS -> PostgreSQL (`federation_server_keys`) -> remote
  `GET /_refmd/key/v1/server` with TOFU pinning against any previously pinned
  key for `server_name`.
  """
  @spec fetch_remote_key(String.t(), String.t()) :: {:ok, binary()} | {:error, term()}
  def fetch_remote_key(server_name, key_id)
      when is_binary(server_name) and is_binary(key_id) do
    ensure_ets()
    server = String.downcase(String.trim(server_name))
    now_ms = Refmd.Clock.now_ms()

    case lookup_cached_remote_key(server, key_id, now_ms) do
      {:ok, pk} ->
        {:ok, pk}

      :miss ->
        refresh_remote_keys(server, key_id, now_ms)
    end
  end

  @doc "Explicitly pins a verified `ServerKeyDocument` for `server_name` (used by discovery and tests)."
  @spec ingest_remote_document(String.t(), binary()) :: {:ok, map()} | {:error, term()}
  def ingest_remote_document(server_name, doc_bytes)
      when is_binary(server_name) and is_binary(doc_bytes) do
    ensure_ets()
    server = String.downcase(String.trim(server_name))
    now_ms = Refmd.Clock.now_ms()
    pinned = latest_pinned_key(server)

    case Protocol.server_key_document_verify(doc_bytes, server, now_ms, pinned) do
      {:ok, verified} ->
        persist_remote_keys(server, verified, doc_bytes, now_ms)
        {:ok, verified}

      {:error, _} = err ->
        err
    end
  end

  @doc "Clears in-memory ETS key cache (primarily for tests)."
  def clear_cache do
    ensure_ets()
    :ets.delete_all_objects(@ets_table)
    :ok
  end

  ## GenServer callbacks

  @impl true
  def handle_call({:ensure_local_key, server}, _from, state) do
    reply = load_or_create_local_key(server)
    {:reply, reply, state}
  end

  def handle_call({:build_local_doc, server}, _from, state) do
    reply = build_and_cache_local_doc(server)
    {:reply, reply, state}
  end

  def handle_call({:rotate_local_key, server}, _from, state) do
    reply = do_rotate_local_key(server)
    {:reply, reply, state}
  end

  ## Local key management

  defp load_or_create_local_key(server) do
    now_ms = Refmd.Clock.now_ms()
    now_dt = DateTime.from_unix!(now_ms, :millisecond)

    existing =
      from(k in "server_signing_keys",
        where: k.server_name == ^server and k.active == true and k.valid_until > ^now_dt,
        order_by: [desc: k.valid_until],
        limit: 1,
        select: %{
          key_id: k.key_id,
          public_key: k.public_key,
          encrypted_seed: k.encrypted_seed,
          valid_until: k.valid_until
        }
      )
      |> Repo.one()

    case existing do
      %{key_id: key_id, public_key: pk, encrypted_seed: enc, valid_until: valid_until} ->
        with {:ok, seed} <- decrypt_seed(enc) do
          key = %{
            key_id: key_id,
            seed: seed,
            public_key: pk,
            valid_until_ms: Objects.to_unix_ms(valid_until)
          }

          :ets.insert(@ets_table, {{:local_active, server}, key})
          {:ok, key}
        end

      nil ->
        create_local_key(server, now_ms)
    end
  end

  defp create_local_key(server, now_ms) do
    with {:ok, seed, pk} <- Protocol.s2s_generate_signing_key() do
      suffix = :crypto.hash(:sha256, pk) |> binary_part(0, 8) |> Base.url_encode64(padding: false)
      key_id = "ml-dsa-87:" <> suffix
      valid_until_ms = now_ms + @key_ttl_ms
      valid_until = DateTime.from_unix!(valid_until_ms, :millisecond)
      now_dt = DateTime.from_unix!(now_ms, :millisecond)
      encrypted = encrypt_seed(seed)

      Repo.insert_all(
        "server_signing_keys",
        [
          %{
            key_id: key_id,
            server_name: server,
            public_key: pk,
            encrypted_seed: encrypted,
            active: true,
            valid_until: valid_until,
            inserted_at: now_dt,
            updated_at: now_dt
          }
        ],
        on_conflict: :nothing
      )

      key = %{key_id: key_id, seed: seed, public_key: pk, valid_until_ms: valid_until_ms}
      :ets.insert(@ets_table, {{:local_active, server}, key})
      :ets.delete(@ets_table, {:local_doc, server})
      {:ok, key}
    end
  end

  defp do_rotate_local_key(server) do
    now_ms = Refmd.Clock.now_ms()
    now_dt = DateTime.from_unix!(now_ms, :millisecond)
    expired_at = DateTime.from_unix!(now_ms + @old_key_retention_ms, :millisecond)

    from(k in "server_signing_keys",
      where: k.server_name == ^server and k.active == true
    )
    |> Repo.update_all(set: [active: false, expired_at: expired_at, updated_at: now_dt])

    :ets.delete(@ets_table, {:local_active, server})
    :ets.delete(@ets_table, {:local_doc, server})
    create_local_key(server, now_ms)
  end

  defp build_and_cache_local_doc(server) do
    with {:ok, active} <- load_or_create_local_key(server) do
      now_ms = Refmd.Clock.now_ms()
      now_dt = DateTime.from_unix!(now_ms, :millisecond)

      old_rows =
        from(k in "server_signing_keys",
          where:
            k.server_name == ^server and k.key_id != ^active.key_id and
              (is_nil(k.expired_at) or k.expired_at > ^now_dt),
          order_by: [desc: k.inserted_at],
          limit: 4,
          select: %{
            key_id: k.key_id,
            public_key: k.public_key,
            encrypted_seed: k.encrypted_seed,
            expired_at: k.expired_at,
            valid_until: k.valid_until
          }
        )
        |> Repo.all()

      old_keys =
        Enum.map(old_rows, fn r ->
          exp = Objects.to_unix_ms(r.expired_at || r.valid_until)
          {r.key_id, r.public_key, exp}
        end)

      prev_seeds =
        Enum.flat_map(old_rows, fn r ->
          case decrypt_seed(r.encrypted_seed) do
            {:ok, seed} -> [{r.key_id, seed}]
            _ -> []
          end
        end)

      case Protocol.server_key_document_sign(
             active.seed,
             server,
             active.key_id,
             active.valid_until_ms,
             old_keys,
             prev_seeds
           ) do
        {:ok, doc} ->
          cache_until = min(active.valid_until_ms, now_ms + 3_600_000)
          :ets.insert(@ets_table, {{:local_doc, server}, {doc, cache_until}})
          {:ok, doc}

        error ->
          error
      end
    end
  end

  ## Remote TOFU key store

  defp lookup_cached_remote_key(server, key_id, now_ms) do
    case :ets.lookup(@ets_table, {:remote, server, key_id}) do
      [{_, %{public_key: pk, valid_until_ms: valid_until, expired_at_ms: expired_at}}] ->
        if key_usable_at?(valid_until, expired_at, now_ms), do: {:ok, pk}, else: :miss

      _ ->
        row =
          from(k in "federation_server_keys",
            where: k.server_name == ^server and k.key_id == ^key_id,
            select: %{
              public_key: k.public_key,
              valid_until: k.valid_until,
              expired_at: k.expired_at
            }
          )
          |> Repo.one()

        case row do
          %{public_key: pk, valid_until: valid_until, expired_at: expired_at} ->
            valid_ms = Objects.to_unix_ms(valid_until)
            exp_ms = expired_at && Objects.to_unix_ms(expired_at)

            if key_usable_at?(valid_ms, exp_ms, now_ms) do
              :ets.insert(
                @ets_table,
                {{:remote, server, key_id},
                 %{public_key: pk, valid_until_ms: valid_ms, expired_at_ms: exp_ms}}
              )

              {:ok, pk}
            else
              :miss
            end

          nil ->
            :miss
        end
    end
  end

  defp key_usable_at?(valid_until_ms, nil, now_ms), do: valid_until_ms > now_ms

  defp key_usable_at?(_valid_until_ms, expired_at_ms, now_ms),
    do: expired_at_ms > now_ms

  defp refresh_remote_keys(server, wanted_key_id, now_ms) do
    with {:ok, %{status: 200, body: body}} <-
           HttpClient.unsigned_get(server, "/_refmd/key/v1/server",
             deadline_ms: 4_000,
             body_limit: 256 * 1024
           ),
         {:ok, doc_bytes} <- extract_key_document_bytes(body),
         {:ok, _verified} <- ingest_remote_document(server, doc_bytes),
         {:ok, pk} <- lookup_cached_remote_key(server, wanted_key_id, now_ms) do
      {:ok, pk}
    else
      {:ok, %{status: status}} -> {:error, {:key_fetch_failed, status}}
      {:error, reason} -> {:error, reason}
      :miss -> {:error, :unknown_key_id}
    end
  end

  defp extract_key_document_bytes(body) when is_binary(body) do
    case Jason.decode(body) do
      {:ok, %{"document" => b64}} when is_binary(b64) ->
        case Base.decode64(b64) do
          {:ok, raw} -> {:ok, raw}
          :error -> {:error, :invalid_key_document}
        end

      _ ->
        {:error, :invalid_key_document}
    end
  end

  defp latest_pinned_key(server) do
    row =
      from(k in "federation_server_keys",
        where: k.server_name == ^server and is_nil(k.expired_at),
        order_by: [desc: k.valid_until],
        limit: 1,
        select: {k.key_id, k.public_key}
      )
      |> Repo.one()

    case row do
      {key_id, pk} -> {key_id, pk}
      nil -> nil
    end
  end

  defp persist_remote_keys(server, verified, raw_doc, now_ms) do
    now_dt = DateTime.from_unix!(now_ms, :millisecond)
    valid_until_ms = verified.valid_until_ts
    valid_until_dt = DateTime.from_unix!(valid_until_ms, :millisecond)

    active_rows =
      Enum.map(verified.verify_keys, fn {key_id, pk} ->
        :ets.insert(
          @ets_table,
          {{:remote, server, key_id},
           %{public_key: pk, valid_until_ms: valid_until_ms, expired_at_ms: nil}}
        )

        %{
          server_name: server,
          key_id: key_id,
          public_key: pk,
          valid_until: valid_until_dt,
          expired_at: nil,
          raw_document: raw_doc,
          pinned_at: now_dt,
          inserted_at: now_dt,
          updated_at: now_dt
        }
      end)

    old_rows =
      Enum.map(verified.old_verify_keys, fn {key_id, pk, expired_ts} ->
        exp_dt = DateTime.from_unix!(expired_ts, :millisecond)

        :ets.insert(
          @ets_table,
          {{:remote, server, key_id},
           %{public_key: pk, valid_until_ms: valid_until_ms, expired_at_ms: expired_ts}}
        )

        %{
          server_name: server,
          key_id: key_id,
          public_key: pk,
          valid_until: valid_until_dt,
          expired_at: exp_dt,
          raw_document: raw_doc,
          pinned_at: now_dt,
          inserted_at: now_dt,
          updated_at: now_dt
        }
      end)

    rows = active_rows ++ old_rows

    if rows != [] do
      Repo.insert_all("federation_server_keys", rows,
        on_conflict:
          {:replace, [:public_key, :valid_until, :expired_at, :raw_document, :updated_at]},
        conflict_target: [:server_name, :key_id]
      )
    end

    :ok
  end

  ## At-rest encryption for local ML-DSA-87 signing seed

  defp wrapping_key do
    secret = RefmdWeb.Endpoint.config(:secret_key_base) || "dev-fallback-secret-key-base"
    :crypto.hash(:sha256, @seed_aad <> ":" <> secret)
  end

  defp encrypt_seed(seed) when is_binary(seed) do
    iv = :crypto.strong_rand_bytes(12)

    {ct, tag} =
      :crypto.crypto_one_time_aead(:aes_256_gcm, wrapping_key(), iv, seed, @seed_aad, true)

    <<1, iv::binary-size(12), tag::binary-size(16), ct::binary>>
  end

  defp decrypt_seed(<<1, iv::binary-size(12), tag::binary-size(16), ct::binary>>) do
    case :crypto.crypto_one_time_aead(:aes_256_gcm, wrapping_key(), iv, ct, @seed_aad, tag, false) do
      plain when is_binary(plain) -> {:ok, plain}
      :error -> {:error, :seed_decrypt_failed}
    end
  end

  defp decrypt_seed(_), do: {:error, :seed_decrypt_failed}

  defp ensure_ets do
    case :ets.whereis(@ets_table) do
      :undefined ->
        try do
          :ets.new(@ets_table, [:named_table, :public, :set, read_concurrency: true])
        rescue
          ArgumentError -> :ok
        end

      _ ->
        :ok
    end
  end
end
