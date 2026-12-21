defmodule Refmd.Federation.ServerKeyStore do
  @moduledoc """
  Manages the local homeserver's ML-DSA-87 S2S signing keypair(s) and the
  TOFU-pinned cache of remote homeservers' verification keys.

  - Local seeds are encrypted at rest in `server_signing_keys` using AES-256-GCM
    with a key derived via HKDF-SHA256 from `REFMD_SERVER_KEY_ENCRYPTION_SECRET`
    (or `secret_key_base`, failing closed if unset).
  - Multi-replica first-boot creation is serialized via PostgreSQL advisory lock
    plus a partial unique index `WHERE active = true`.
  - Active local keys proactively rotate 24h before `valid_until`, attesting the
    new document with the retiring key for seamless TOFU chain verification.
  - Remote server keys are fetched with per-domain 60s refresh cooldown (blocking
    random-`key_id` outbound reflection DoS), verified cryptographically via
    `Refmd.Protocol.server_key_document_verify/4` against the most recently pinned key,
    and persisted atomically.
  """

  use GenServer

  import Ecto.Query

  alias Refmd.Federation.Config
  alias Refmd.Federation.ServerKeyStore.Remote
  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.Objects

  @ets_table :refmd_federation_keys
  @doc false
  def ets_table, do: @ets_table
  # 6 days leaves 24h clock-skew headroom inside protocol MAX_SERVER_KEY_VALIDITY_MS (7 days).
  @key_ttl_ms 6 * 24 * 60 * 60 * 1000
  @proactive_rotate_window_ms 24 * 60 * 60 * 1000
  @old_key_retention_ms 48 * 60 * 60 * 1000
  @seed_aad "refmd.server_signing_key.v1"

  def start_link(opts \\ []) do
    GenServer.start_link(__MODULE__, opts, name: __MODULE__)
  end

  @impl true
  def init(_opts), do: {:ok, %{}}

  @doc "Returns `{:ok, %{key_id, seed, public_key, valid_until_ms}}` for this homeserver."
  @spec local_active_key() :: {:ok, map()} | {:error, term()}
  def local_active_key do
    server = Config.server_name()
    now_ms = Refmd.Clock.now_ms()

    case :ets.lookup(@ets_table, {:local_active, server}) do
      [{_, %{valid_until_ms: valid_until} = key}]
      when valid_until > now_ms + @proactive_rotate_window_ms ->
        {:ok, key}

      _ ->
        GenServer.call(__MODULE__, {:ensure_local_key, server}, 15_000)
    end
  end

  @doc "Returns the signed `ServerKeyDocument` binary for this homeserver."
  @spec local_key_document() :: {:ok, binary()} | {:error, term()}
  def local_key_document do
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
    GenServer.call(__MODULE__, {:rotate_local_key, Config.server_name()}, 15_000)
  end

  @doc """
  Resolves and verifies the ML-DSA-87 public key for `(server_name, key_id)`.
  """
  @spec fetch_remote_key(String.t(), String.t()) :: {:ok, binary()} | {:error, term()}
  def fetch_remote_key(server_name, key_id)
      when is_binary(server_name) and is_binary(key_id) do
    Remote.fetch_remote_key(server_name, key_id)
  end

  @doc "Explicitly pins a verified `ServerKeyDocument` for `server_name`."
  @spec ingest_remote_document(String.t(), binary()) :: {:ok, map()} | {:error, term()}
  def ingest_remote_document(server_name, doc_bytes)
      when is_binary(server_name) and is_binary(doc_bytes) do
    Remote.ingest_remote_document(server_name, doc_bytes)
  end

  @doc "Clears in-memory ETS key cache (primarily for tests)."
  def clear_cache do
    Refmd.Federation.State.clear_all()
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

  ## Local key management (serialized via PG advisory lock across replicas)

  defp load_or_create_local_key(server) do
    now_ms = Refmd.Clock.now_ms()

    Repo.transaction(fn ->
      Repo.query!("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))", [
        "server_signing_key:" <> server
      ])

      existing =
        from(k in "server_signing_keys",
          where: k.server_name == ^server and k.active == true,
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
          valid_ms = Objects.to_unix_ms(valid_until)

          if valid_ms > now_ms + @proactive_rotate_window_ms do
            case decrypt_seed(enc) do
              {:ok, seed} ->
                key = %{key_id: key_id, seed: seed, public_key: pk, valid_until_ms: valid_ms}
                :ets.insert(@ets_table, {{:local_active, server}, key})
                key

              {:error, reason} ->
                Repo.rollback(reason)
            end
          else
            # Proactively rotate before expiry, retiring the previous key with a 48h overlap.
            case retire_and_create_local_key(server, now_ms) do
              {:ok, key} -> key
              {:error, reason} -> Repo.rollback(reason)
            end
          end

        nil ->
          case create_local_key(server, now_ms) do
            {:ok, key} -> key
            {:error, reason} -> Repo.rollback(reason)
          end
      end
    end)
  end

  defp do_rotate_local_key(server) do
    now_ms = Refmd.Clock.now_ms()

    Repo.transaction(fn ->
      Repo.query!("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))", [
        "server_signing_key:" <> server
      ])

      case retire_and_create_local_key(server, now_ms) do
        {:ok, key} -> key
        {:error, reason} -> Repo.rollback(reason)
      end
    end)
  end

  defp retire_and_create_local_key(server, now_ms) do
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
          exp = min(Objects.to_unix_ms(r.expired_at || r.valid_until), active.valid_until_ms)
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

  ## At-rest HKDF-SHA256 + AES-256-GCM encryption for local ML-DSA-87 seed

  defp wrapping_key do
    secret =
      Keyword.get(Application.get_env(:refmd, Refmd.Federation, []), :key_encryption_secret) ||
        Keyword.get(Application.get_env(:refmd, RefmdWeb.Endpoint, []), :secret_key_base) ||
        raise "Refmd.Federation.ServerKeyStore requires secret_key_base or REFMD_SERVER_KEY_ENCRYPTION_SECRET"

    prk = :crypto.mac(:hmac, :sha256, @seed_aad, secret)
    :crypto.mac(:hmac, :sha256, prk, @seed_aad <> <<1>>)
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
end
