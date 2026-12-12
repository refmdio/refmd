defmodule RefmdWeb.GitRelay.Limits do
  @moduledoc """
  Tracks single-use relay token consumption and per-user concurrent tunnel
  limits. Automatically releases a user's tunnel slot when the WebSocket
  process exits.
  """

  use GenServer

  @table_jti :refmd_git_relay_jti
  @table_active :refmd_git_relay_active
  @max_concurrent_default 4
  @cleanup_interval_ms 60_000
  @jti_ttl_ms 90_000

  def start_link(opts \\ []) do
    GenServer.start_link(__MODULE__, opts, name: __MODULE__)
  end

  @doc "Marks `jti` as spent if unused; returns `:ok` or `{:error, :replayed}`."
  @spec consume_jti(String.t()) :: :ok | {:error, :replayed}
  def consume_jti(jti) when is_binary(jti) do
    now = System.monotonic_time(:millisecond)

    if :ets.insert_new(@table_jti, {jti, now + @jti_ttl_ms}) do
      :ok
    else
      {:error, :replayed}
    end
  end

  @doc "Acquires a concurrent relay tunnel slot for `user_id` owned by `pid`."
  @spec acquire(String.t(), pid()) :: :ok | {:error, :too_many_connections}
  def acquire(user_id, pid \\ self()) when is_binary(user_id) and is_pid(pid) do
    GenServer.call(__MODULE__, {:acquire, user_id, pid})
  end

  @impl true
  def init(_opts) do
    :ets.new(@table_jti, [:named_table, :set, :public, write_concurrency: true])
    :ets.new(@table_active, [:named_table, :bag, :protected])
    schedule_cleanup()
    {:ok, %{monitors: %{}}}
  end

  @impl true
  def handle_call({:acquire, user_id, pid}, _from, state) do
    max =
      Application.get_env(:refmd, :git_relay, [])
      |> Keyword.get(:max_concurrent_per_user, @max_concurrent_default)

    current = :ets.lookup(@table_active, user_id) |> length()

    if current >= max do
      {:reply, {:error, :too_many_connections}, state}
    else
      ref = Process.monitor(pid)
      :ets.insert(@table_active, {user_id, ref})
      {:reply, :ok, put_in(state, [:monitors, ref], user_id)}
    end
  end

  @impl true
  def handle_info({:DOWN, ref, :process, _pid, _reason}, state) do
    case Map.pop(state.monitors, ref) do
      {nil, _} ->
        {:noreply, state}

      {user_id, monitors} ->
        :ets.delete_object(@table_active, {user_id, ref})
        {:noreply, %{state | monitors: monitors}}
    end
  end

  @impl true
  def handle_info(:cleanup, state) do
    now = System.monotonic_time(:millisecond)
    :ets.select_delete(@table_jti, [{{:"$1", :"$2"}, [{:<, :"$2", now}], [true]}])
    schedule_cleanup()
    {:noreply, state}
  end

  defp schedule_cleanup do
    Process.send_after(self(), :cleanup, @cleanup_interval_ms)
  end
end
