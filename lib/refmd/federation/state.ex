defmodule Refmd.Federation.State do
  @moduledoc """
  Supervised owner of all federation ETS tables (`:refmd_federation_keys`,
  `:refmd_federation_well_known`, `:refmd_federation_circuits`,
  `:refmd_federation_semaphore`, `:refmd_federation_cooldowns`).

  Owning these tables inside a permanent GenServer started before `Oban` and
  `RefmdWeb.Endpoint` guarantees that transient HTTP handler or task exits can
  never destroy caches, semaphores, or circuit breakers.
  """

  use GenServer

  @tables [
    :refmd_federation_keys,
    :refmd_federation_well_known,
    :refmd_federation_circuits,
    :refmd_federation_semaphore,
    :refmd_federation_cooldowns,
    :refmd_federation_presence_nonces,
    :refmd_federation_peer_cache
  ]

  def start_link(opts \\ []) do
    GenServer.start_link(__MODULE__, opts, name: __MODULE__)
  end

  @impl true
  def init(_opts) do
    for table <- @tables do
      if :ets.whereis(table) == :undefined do
        :ets.new(table, [
          :named_table,
          :public,
          :set,
          read_concurrency: true,
          write_concurrency: true
        ])
      end
    end

    {:ok, %{}}
  end

  @cooldown_table :refmd_federation_cooldowns
  @max_cooldown_entries 4_096
  @presence_nonce_table :refmd_federation_presence_nonces
  @max_presence_nonces 16_384
  @peer_cache_table :refmd_federation_peer_cache
  @max_peer_cache_entries 4_096

  @doc """
  Inserts a cooldown entry into `:refmd_federation_cooldowns`, pruning expired
  entries whenever the table reaches `#{@max_cooldown_entries}` entries so an
  adversary cannot grow it without bound.
  """
  def put_cooldown(key, until_ms, now_ms) do
    if :ets.info(@cooldown_table, :size) >= @max_cooldown_entries do
      :ets.select_delete(@cooldown_table, [{{:_, :"$1"}, [{:"=<", :"$1", now_ms}], [true]}])

      if :ets.info(@cooldown_table, :size) >= @max_cooldown_entries do
        :ets.delete_all_objects(@cooldown_table)
      end
    end

    :ets.insert(@cooldown_table, {key, until_ms})
    :ok
  end

  @doc "Checks whether an ephemeral presence S2S nonce has already been used."
  def presence_nonce_replayed?(origin, nonce, now_ms) do
    case :ets.lookup(@presence_nonce_table, {origin, nonce}) do
      [{_, expires_at_ms}] when expires_at_ms > now_ms -> true
      _ -> false
    end
  end

  @doc "Atomically records an ephemeral presence S2S nonce in bounded ETS (zero DB writes)."
  def record_presence_nonce(origin, nonce, expires_at_ms, now_ms) do
    if :ets.info(@presence_nonce_table, :size) >= @max_presence_nonces do
      :ets.select_delete(@presence_nonce_table, [
        {{:_, :"$1"}, [{:"=<", :"$1", now_ms}], [true]}
      ])

      if :ets.info(@presence_nonce_table, :size) >= @max_presence_nonces do
        :ets.delete_all_objects(@presence_nonce_table)
      end
    end

    key = {origin, nonce}

    if :ets.insert_new(@presence_nonce_table, {key, expires_at_ms}) do
      :ok
    else
      # Allow reuse only if the previous entry has already expired.
      replaced =
        :ets.select_replace(@presence_nonce_table, [
          {{key, :"$1"}, [{:"=<", :"$1", now_ms}], [{{{:const, key}, expires_at_ms}}]}
        ])

      if replaced == 1, do: :ok, else: {:error, :replayed}
    end
  end

  @doc "Clears ephemeral presence nonces (for tests)."
  def clear_presence_nonces do
    if :ets.whereis(@presence_nonce_table) != :undefined do
      :ets.delete_all_objects(@presence_nonce_table)
    end

    :ok
  end

  @doc "Reads a cached workspace peer list if unexpired."
  def get_cached_peers(workspace, now_ms) do
    case :ets.lookup(@peer_cache_table, workspace) do
      [{_, peers, expires_at_ms}] when expires_at_ms > now_ms -> {:ok, peers}
      _ -> :miss
    end
  end

  @doc "Caches a workspace's participating peer list in bounded ETS."
  def put_cached_peers(workspace, peers, ttl_ms, now_ms) do
    if :ets.info(@peer_cache_table, :size) >= @max_peer_cache_entries do
      :ets.select_delete(@peer_cache_table, [
        {{:_, :_, :"$1"}, [{:"=<", :"$1", now_ms}], [true]}
      ])

      if :ets.info(@peer_cache_table, :size) >= @max_peer_cache_entries do
        :ets.delete_all_objects(@peer_cache_table)
      end
    end

    :ets.insert(@peer_cache_table, {workspace, peers, now_ms + ttl_ms})
    :ok
  end

  @doc "Invalidates the cached peer list for `workspace`."
  def invalidate_cached_peers(workspace) do
    if :ets.whereis(@peer_cache_table) != :undefined do
      :ets.delete(@peer_cache_table, workspace)
    end

    :ok
  end

  @doc "Clears all federation ETS tables (for tests)."
  def clear_all do
    for table <- @tables do
      if :ets.whereis(table) != :undefined do
        :ets.delete_all_objects(table)
      end
    end

    :ok
  end
end
