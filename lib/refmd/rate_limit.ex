defmodule Refmd.RateLimit do
  @moduledoc """
  Counters for rate limits.

  Defaults to in-memory ETS (`Hammer.ETS.FixWindow`) per node. In multi-node
  deployments, set `REFMD_RATE_LIMIT_BACKEND=postgres`
  (`config :refmd, Refmd.RateLimit, backend: :postgres`) to share fixed-window
  counters atomically across all nodes via PostgreSQL's `rate_limit_buckets`
  table (updating expired buckets in place and pruning stale rows on the clean
  interval).
  """

  @table __MODULE__
  @algorithm Hammer.ETS.FixWindow

  def child_spec(opts) do
    %{id: __MODULE__, start: {__MODULE__, :start_link, [opts]}, type: :worker}
  end

  def start_link(opts) do
    opts =
      opts
      |> Keyword.put(:table, @table)
      |> Keyword.put_new(:clean_period, :timer.minutes(1))
      |> Keyword.put_new(:algorithm, @algorithm)
      |> Keyword.put(:before_clean, fn _alg, _entries ->
        if backend() == :postgres, do: prune_postgres()
      end)

    Hammer.ETS.start_link(opts)
  end

  @doc "Returns the active backend (`:ets` or `:postgres`)."
  @spec backend() :: :ets | :postgres
  def backend do
    case Application.get_env(:refmd, __MODULE__, [])[:backend] do
      :postgres -> :postgres
      _ -> :ets
    end
  end

  def hit(key, scale, limit) do
    hit(key, scale, limit, 1)
  end

  def hit(key, scale, limit, increment)
      when is_integer(scale) and scale > 0 and is_integer(limit) do
    case backend() do
      :postgres -> pg_hit(key, scale, limit, increment)
      :ets -> @algorithm.hit(@table, key, scale, limit, increment)
    end
  end

  @doc "Purges expired buckets from PostgreSQL when using the `:postgres` backend."
  @spec prune_postgres() :: :ok
  def prune_postgres do
    now_ms = System.system_time(:millisecond)
    _ = Refmd.Repo.query("DELETE FROM rate_limit_buckets WHERE expires_at <= $1", [now_ms])
    :ok
  end

  defp pg_hit(key, scale, limit, increment) do
    now_ms = System.system_time(:millisecond)
    bucket_start = div(now_ms, scale) * scale
    expires_at = bucket_start + scale
    # Key by (logical key, scale) so expired windows overwrite in place
    # instead of accumulating new rows on every tick.
    bucket_key = "#{key}:#{scale}"

    sql = """
    INSERT INTO rate_limit_buckets (key, count, expires_at)
    VALUES ($1, $2, $3)
    ON CONFLICT (key) DO UPDATE
      SET count = CASE
            WHEN rate_limit_buckets.expires_at <= $4 THEN $2
            ELSE rate_limit_buckets.count + $2
          END,
          expires_at = CASE
            WHEN rate_limit_buckets.expires_at <= $4 THEN $3
            ELSE rate_limit_buckets.expires_at
          END
    RETURNING count, expires_at
    """

    case Refmd.Repo.query(sql, [bucket_key, increment, expires_at, now_ms]) do
      {:ok, %{rows: [[count, _exp]]}} when count <= limit ->
        {:allow, count}

      {:ok, %{rows: [[_count, exp]]}} ->
        {:deny, max(exp - now_ms, 1)}

      {:error, _} ->
        @algorithm.hit(@table, key, scale, limit, increment)
    end
  end
end
