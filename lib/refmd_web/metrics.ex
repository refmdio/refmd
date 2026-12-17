defmodule RefmdWeb.Metrics do
  @moduledoc """
  Lightweight zero-dependency Prometheus metrics collector.

  Attaches to Phoenix and Ecto Telemetry events, maintains bounded lock-free
  ETS counters (HTTP methods are normalized to a fixed allowlist so untrusted
  verbs cannot grow ETS memory), and formats standard Prometheus text
  exposition (`0.0.4`) along with live BEAM VM gauges.
  """

  use GenServer

  @table :refmd_prometheus_metrics
  @handler_id "refmd-prometheus-metrics"
  @allowed_methods ~w(GET POST PUT PATCH DELETE HEAD OPTIONS)

  def start_link(opts \\ []) do
    GenServer.start_link(__MODULE__, opts, name: __MODULE__)
  end

  @impl true
  def init(_opts) do
    :ets.new(@table, [:named_table, :public, :set, {:write_concurrency, true}])

    :telemetry.attach_many(
      @handler_id,
      [
        [:phoenix, :endpoint, :stop],
        [:refmd, :repo, :query]
      ],
      &__MODULE__.handle_event/4,
      nil
    )

    {:ok, %{}}
  end

  @impl true
  def terminate(_reason, _state) do
    :telemetry.detach(@handler_id)
    :ok
  end

  @doc false
  def handle_event([:phoenix, :endpoint, :stop], %{duration: duration}, %{conn: conn}, _config) do
    status_class = "#{div(conn.status || 200, 100)}xx"
    method = normalize_method(conn.method)
    bump({:http_requests_total, method, status_class}, 1)

    bump(
      {:http_duration_us_sum, method, status_class},
      System.convert_time_unit(duration, :native, :microsecond)
    )
  rescue
    _ -> :ok
  end

  def handle_event([:refmd, :repo, :query], %{total_time: total}, _meta, _config) do
    bump(:repo_queries_total, 1)
    bump(:repo_query_duration_us_sum, System.convert_time_unit(total, :native, :microsecond))
  rescue
    _ -> :ok
  end

  def handle_event(_event, _measurements, _metadata, _config), do: :ok

  @doc "Renders all counters and live BEAM VM gauges in Prometheus 0.0.4 text format."
  @spec scrape() :: String.t()
  def scrape do
    mem = :erlang.memory()
    proc_count = :erlang.system_info(:process_count)
    proc_limit = :erlang.system_info(:process_limit)
    run_queue = :erlang.statistics(:total_run_queue_lengths)

    entries =
      if :ets.whereis(@table) != :undefined,
        do: @table |> :ets.tab2list() |> Enum.sort(),
        else: []

    req_lines =
      for {{:http_requests_total, method, status}, count} <- entries do
        ~s(refmd_http_requests_total{method="#{escape_label(method)}",status="#{escape_label(status)}"} #{count})
      end

    dur_lines =
      for {{:http_duration_us_sum, method, status}, sum_us} <- entries do
        seconds = Float.round(sum_us / 1_000_000, 6)

        ~s(refmd_http_request_duration_seconds_sum{method="#{escape_label(method)}",status="#{escape_label(status)}"} #{seconds})
      end

    repo_queries = lookup(:repo_queries_total)
    repo_seconds = Float.round(lookup(:repo_query_duration_us_sum) / 1_000_000, 6)

    ([
       "# HELP refmd_vm_memory_bytes BEAM VM memory usage in bytes.",
       "# TYPE refmd_vm_memory_bytes gauge",
       ~s(refmd_vm_memory_bytes{area="total"} #{Keyword.get(mem, :total, 0)}),
       ~s(refmd_vm_memory_bytes{area="processes"} #{Keyword.get(mem, :processes, 0)}),
       ~s(refmd_vm_memory_bytes{area="ets"} #{Keyword.get(mem, :ets, 0)}),
       ~s(refmd_vm_memory_bytes{area="binary"} #{Keyword.get(mem, :binary, 0)}),
       "# HELP refmd_vm_processes Current BEAM process count.",
       "# TYPE refmd_vm_processes gauge",
       "refmd_vm_processes #{proc_count}",
       "# HELP refmd_vm_process_limit Configured BEAM process limit.",
       "# TYPE refmd_vm_process_limit gauge",
       "refmd_vm_process_limit #{proc_limit}",
       "# HELP refmd_vm_run_queue_length Total BEAM scheduler run queue length.",
       "# TYPE refmd_vm_run_queue_length gauge",
       "refmd_vm_run_queue_length #{run_queue}",
       "# HELP refmd_repo_queries_total Total Ecto Repo queries executed.",
       "# TYPE refmd_repo_queries_total counter",
       "refmd_repo_queries_total #{repo_queries}",
       "# HELP refmd_repo_query_duration_seconds_sum Cumulative Ecto query execution time in seconds.",
       "# TYPE refmd_repo_query_duration_seconds_sum counter",
       "refmd_repo_query_duration_seconds_sum #{repo_seconds}",
       "# HELP refmd_http_requests_total Total HTTP requests handled.",
       "# TYPE refmd_http_requests_total counter"
     ] ++
       req_lines ++
       [
         "# HELP refmd_http_request_duration_seconds_sum Cumulative HTTP request duration in seconds.",
         "# TYPE refmd_http_request_duration_seconds_sum counter"
       ] ++ dur_lines)
    |> Enum.join("\n")
    |> Kernel.<>("\n")
  end

  defp normalize_method(method) when method in @allowed_methods, do: method
  defp normalize_method(_), do: "OTHER"

  defp bump(key, delta) do
    if :ets.whereis(@table) != :undefined do
      :ets.update_counter(@table, key, {2, delta}, {key, 0})
    end
  end

  defp lookup(key) do
    if :ets.whereis(@table) != :undefined do
      case :ets.lookup(@table, key) do
        [{^key, val}] -> val
        _ -> 0
      end
    else
      0
    end
  end

  defp escape_label(str) do
    str
    |> to_string()
    |> String.replace("\\", "\\\\")
    |> String.replace("\"", "\\\"")
    |> String.replace("\n", "\\n")
  end
end
