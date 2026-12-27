defmodule Refmd.Federation.State do
  @moduledoc """
  Supervised owner of all federation ETS tables (`:refmd_federation_keys`,
  `:refmd_federation_well_known`, `:refmd_federation_circuits`,
  `:refmd_federation_semaphore`, `:refmd_federation_cooldowns`,
  `:refmd_federation_presence_nonces`, `:refmd_federation_peer_cache`).

  Owning these tables inside a permanent GenServer started after the PubSub
  process and before `Oban` and the web endpoint guarantees that transient HTTP
  handler or task exits can never destroy caches, semaphores, or circuit
  breakers, and allows cluster-wide peer-cache invalidation via PubSub.
  """

  use GenServer

  import Ecto.Query

  alias Refmd.Repo

  @tables [
    :refmd_federation_keys,
    :refmd_federation_well_known,
    :refmd_federation_circuits,
    :refmd_federation_semaphore,
    :refmd_federation_cooldowns,
    :refmd_federation_presence_nonces,
    :refmd_federation_peer_cache
  ]

  @keys_table :refmd_federation_keys
  @cooldown_table :refmd_federation_cooldowns
  @max_cooldown_entries 4_096
  @presence_nonce_table :refmd_federation_presence_nonces
  @max_presence_nonces 131_072
  @peer_cache_table :refmd_federation_peer_cache
  @max_peer_cache_entries 4_096
  @peer_cache_topic "federation:peer_cache"
  @day_ms 24 * 60 * 60 * 1000

  @doc false
  def keys_table, do: @keys_table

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

    if Process.whereis(Refmd.PubSub) != nil do
      Phoenix.PubSub.subscribe(Refmd.PubSub, @peer_cache_topic)
    end

    {:ok, %{}}
  end

  @impl true
  def handle_call({:put_peers, workspace, peers, ttl_ms, now_ms, expected_gen}, _from, state) do
    if peer_cache_gen(workspace) == expected_gen do
      if :ets.info(@peer_cache_table, :size) >= @max_peer_cache_entries do
        :ets.select_delete(@peer_cache_table, [
          {{{:peers, :_}, :_, :"$1"}, [{:"=<", :"$1", now_ms}], [true]}
        ])

        if :ets.info(@peer_cache_table, :size) >= @max_peer_cache_entries do
          :ets.select_delete(@peer_cache_table, [{{{:peers, :_}, :_, :_}, [], [true]}])
        end
      end

      :ets.insert(@peer_cache_table, {{:peers, workspace}, peers, now_ms + ttl_ms})
    end

    {:reply, :ok, state}
  end

  def handle_call({:invalidate_peers, workspace}, _from, state) do
    do_invalidate_local(workspace)
    {:reply, :ok, state}
  end

  @impl true
  def handle_info({:invalidate_peers, workspace}, state) do
    do_invalidate_local(workspace)
    {:noreply, state}
  end

  def handle_info(_msg, state), do: {:noreply, state}

  defp do_invalidate_local(workspace) do
    if :ets.whereis(@peer_cache_table) != :undefined do
      :ets.update_counter(@peer_cache_table, :global_gen, {2, 1}, {:global_gen, 0})
      :ets.delete(@peer_cache_table, {:peers, workspace})
    end

    :ok
  end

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

  @doc """
  Atomically records an ephemeral presence S2S nonce in bounded ETS (zero DB writes).

  Never wipes active nonces on overflow: prunes expired entries first and fails
  closed with `{:error, :rate_limited}` if the safety ceiling is still reached.
  """
  @spec record_presence_nonce(String.t(), binary(), integer(), integer()) ::
          :ok | {:error, :replayed | :rate_limited}
  def record_presence_nonce(origin, nonce, expires_at_ms, now_ms) do
    if :ets.info(@presence_nonce_table, :size) >= @max_presence_nonces do
      :ets.select_delete(@presence_nonce_table, [
        {{:_, :"$1"}, [{:"=<", :"$1", now_ms}], [true]}
      ])
    end

    if :ets.info(@presence_nonce_table, :size) >= @max_presence_nonces do
      {:error, :rate_limited}
    else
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
  end

  @doc "Clears ephemeral presence nonces (for tests)."
  def clear_presence_nonces do
    if :ets.whereis(@presence_nonce_table) != :undefined do
      :ets.delete_all_objects(@presence_nonce_table)
    end

    :ok
  end

  @doc "Checks whether a persistent S2S request nonce has already been used."
  @spec s2s_nonce_replayed?(String.t(), binary(), integer()) :: boolean()
  def s2s_nonce_replayed?(origin, nonce, now_ms) do
    now_dt = DateTime.from_unix!(now_ms, :millisecond)

    from(n in "federation_s2s_nonces",
      where: n.origin == ^origin and n.nonce == ^nonce and n.expires_at > ^now_dt,
      select: 1,
      limit: 1
    )
    |> Repo.exists?()
  end

  @doc """
  Atomically records a persistent S2S request nonce in PostgreSQL so replay
  protection holds across replicas and restarts.
  """
  @spec record_s2s_nonce(String.t(), binary(), integer(), integer()) :: :ok | {:error, :replayed}
  def record_s2s_nonce(origin, nonce, expires_at_ms, now_ms) do
    now_dt = DateTime.from_unix!(now_ms, :millisecond)
    expires_at = DateTime.from_unix!(expires_at_ms, :millisecond)

    %{rows: rows} =
      Repo.query!(
        """
        INSERT INTO federation_s2s_nonces (origin, nonce, expires_at)
        VALUES ($1, $2, $3)
        ON CONFLICT (origin, nonce) DO UPDATE
          SET expires_at = EXCLUDED.expires_at
          WHERE federation_s2s_nonces.expires_at <= $4
        RETURNING 1
        """,
        [origin, nonce, expires_at, now_dt]
      )

    if rows == [], do: {:error, :replayed}, else: :ok
  end

  @doc "Clears both persistent S2S nonces and ephemeral presence nonces (for tests)."
  @spec clear_s2s_nonces() :: :ok
  def clear_s2s_nonces do
    from(n in "federation_s2s_nonces") |> Repo.delete_all()
    clear_presence_nonces()
  end

  @doc "Returns the current monotonic peer-cache invalidation generation."
  def peer_cache_gen(_workspace \\ nil) do
    case :ets.lookup(@peer_cache_table, :global_gen) do
      [{_, gen}] -> gen
      _ -> 0
    end
  end

  @doc "Reads a cached active workspace peer list if unexpired (lock-free ETS read)."
  def get_cached_peers(workspace, now_ms) do
    case :ets.lookup(@peer_cache_table, {:peers, workspace}) do
      [{_, peers, expires_at_ms}] when expires_at_ms > now_ms -> {:ok, peers}
      _ -> :miss
    end
  end

  @doc """
  Caches `workspace`'s active peer list only if `peer_cache_gen(workspace)` still
  matches `expected_gen`, preventing TOCTOU resurrection of removed peers.
  """
  def put_cached_peers(workspace, peers, ttl_ms, now_ms, expected_gen) do
    GenServer.call(__MODULE__, {:put_peers, workspace, peers, ttl_ms, now_ms, expected_gen})
  end

  @doc "Invalidates `workspace`'s peer cache immediately on this node and across the cluster."
  def invalidate_cached_peers(workspace) do
    if Process.whereis(__MODULE__) != nil do
      GenServer.call(__MODULE__, {:invalidate_peers, workspace})
    else
      do_invalidate_local(workspace)
    end

    if Process.whereis(Refmd.PubSub) != nil do
      Phoenix.PubSub.broadcast_from(
        Refmd.PubSub,
        Process.whereis(__MODULE__) || self(),
        @peer_cache_topic,
        {:invalidate_peers, workspace}
      )
    end

    :ok
  end

  @doc "Purges expired federation proofs, pending invites, S2S nonces, and stale outbox rows."
  @spec delete_expired_records(DateTime.t()) :: :ok
  def delete_expired_records(%DateTime{} = now) do
    from(p in "removed_workspace_proofs", where: p.expires_at < ^now) |> Repo.delete_all()

    from(i in "federated_invites", where: i.expires_at < ^now and i.status == "pending")
    |> Repo.delete_all()

    from(n in "federation_s2s_nonces", where: n.expires_at < ^now) |> Repo.delete_all()

    outbox_cutoff = DateTime.add(now, -7 * @day_ms, :millisecond)
    from(o in "federation_outbox", where: o.inserted_at < ^outbox_cutoff) |> Repo.delete_all()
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
