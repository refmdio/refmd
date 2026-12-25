# Samples the resource use of a running server node during a measurement:
# from when the file START_FILE appears, if given, until STOP_FILE appears,
# then prints a summary (and appends JSONL metrics when REFMD_PERF_OUT is set):
#
#   elixir --sname stats test/perf/refmd/scripts/stats.exs refmd_perf@HOST STOP_FILE [START_FILE]
#
# Safe to invoke both via `mix run` AND via bare `elixir` (falls back to pure
# stdlib JSONL encoding when `PerfHarness.Schema` is not compiled on code path).

[node_name, stop_file | start] = System.argv()
node = String.to_atom(node_name)
true = Node.connect(node)

for start_file <- start do
  wait = fn wait ->
    unless File.exists?(start_file) do
      Process.sleep(100)
      wait.(wait)
    end
  end

  wait.(wait)
end

call = fn module, function, args -> :erpc.call(node, module, function, args) end

sample_node = fn ->
  call.(:erlang, :apply, [
    fn ->
      kind_of = fn info ->
        case get_in(info, [:dictionary, :"$initial_call"]) do
          {Refmd.Sync.ScopeServer, _, _} ->
            :scope_server

          {Phoenix.Channel.Server, _, _} ->
            :channel

          {Phoenix.Socket, _, _} ->
            :socket

          {mod, _, _} when is_atom(mod) ->
            name = Atom.to_string(mod)

            cond do
              String.starts_with?(name, "Elixir.Bandit") -> :connection
              String.starts_with?(name, "Elixir.RefmdWeb.") -> :channel
              String.starts_with?(name, "Elixir.Phoenix.Channel") -> :channel
              true -> :other
            end

          _ ->
            :other
        end
      end

      by_kind =
        :erlang.processes()
        |> Enum.reduce(%{}, fn pid, acc ->
          case :erlang.process_info(pid, [:memory, :message_queue_len, :dictionary]) do
            :undefined ->
              acc

            info ->
              kind = kind_of.(info)
              mem = info[:memory] || 0
              qlen = info[:message_queue_len] || 0

              Map.update(
                acc,
                kind,
                %{count: 1, memory: mem, max_memory: mem, max_queue: qlen},
                fn prev ->
                  %{
                    count: prev.count + 1,
                    memory: prev.memory + mem,
                    max_memory: max(prev.max_memory, mem),
                    max_queue: max(prev.max_queue, qlen)
                  }
                end
              )
          end
        end)

      %{
        memory: :erlang.memory(),
        run_queue_total: :erlang.statistics(:total_run_queue_lengths_all),
        run_queue_cpu: :erlang.statistics(:total_run_queue_lengths),
        kinds: by_kind
      }
    end,
    []
  ])
end

utilization = fn -> call.(:scheduler, :utilization, [1]) end

extract_util = fn usage, key ->
  Enum.find_value(usage, 0.0, fn
    {^key, value, _} -> value
    _ -> nil
  end)
end

loop = fn loop, samples ->
  if File.exists?(stop_file) do
    Enum.reverse(samples)
  else
    usage = utilization.()

    entry = %{
      total: extract_util.(usage, :total),
      normal: extract_util.(usage, :normal),
      dirty_cpu: extract_util.(usage, :dirty_cpu),
      snapshot: sample_node.()
    }

    loop.(loop, [entry | samples])
  end
end

samples = loop.(loop, [])

if samples == [] do
  IO.puts("WARN: 0 samples collected before #{stop_file} appeared")
  System.halt(0)
end

mb = fn bytes -> Float.round(bytes / 1_048_576, 1) end
avg = fn list -> Enum.sum(list) / max(length(list), 1) end

totals = Enum.map(samples, & &1.total)
normals = Enum.map(samples, & &1.normal)
dirty_cpus = Enum.map(samples, & &1.dirty_cpu)
run_queues = Enum.map(samples, & &1.snapshot.run_queue_total)

IO.puts("samples: #{length(samples)}, ~1 s interval")

IO.puts(
  "scheduler utilization: total mean #{Float.round(avg.(totals) * 100, 1)}% (max #{Float.round(Enum.max(totals) * 100, 1)}%), " <>
    "normal mean #{Float.round(avg.(normals) * 100, 1)}%, " <>
    "dirty_cpu mean #{Float.round(avg.(dirty_cpus) * 100, 1)}% (max #{Float.round(Enum.max(dirty_cpus) * 100, 1)}%), " <>
    "max run_queue=#{Enum.max(run_queues)}"
)

peak = fn key -> samples |> Enum.map(& &1.snapshot.memory[key]) |> Enum.max() end

IO.puts(
  "VM memory peak: total #{mb.(peak.(:total))} MiB, processes #{mb.(peak.(:processes))} MiB, " <>
    "binary #{mb.(peak.(:binary))} MiB, ets #{mb.(peak.(:ets))} MiB"
)

for kind <- [:scope_server, :channel, :socket, :connection] do
  stats = samples |> Enum.map(& &1.snapshot.kinds[kind]) |> Enum.reject(&is_nil/1)

  if stats != [] do
    IO.puts(
      "#{kind}: up to #{Enum.max(Enum.map(stats, & &1.count))} processes, " <>
        "peak total #{mb.(Enum.max(Enum.map(stats, & &1.memory)))} MiB, " <>
        "peak per process #{mb.(Enum.max(Enum.map(stats, & &1.max_memory)))} MiB, " <>
        "longest message queue #{Enum.max(Enum.map(stats, & &1.max_queue))}"
    )
  end
end

if out = System.get_env("REFMD_PERF_OUT") do
  peak_total = peak.(:total) * 1.0

  meta = %{
    dirty_cpu_max_pct: Float.round(Enum.max(dirty_cpus) * 100, 1),
    normal_mean_pct: Float.round(avg.(normals) * 100, 1),
    max_run_queue: Enum.max(run_queues),
    binary_peak_mib: mb.(peak.(:binary))
  }

  if Code.ensure_loaded?(PerfHarness.Schema) do
    PerfHarness.Schema.emit_scalar(
      suite: "server",
      layer: "L4_server",
      perspective: "component",
      platform: "server",
      scenario: nil,
      name: "server.live_vm_memory_peak",
      label: "Live server peak BEAM VM memory",
      unit: "bytes",
      value: peak_total,
      out_path: out,
      meta: meta
    )
  else
    metric = %{
      "suite" => "server",
      "layer" => "L4_server",
      "perspective" => "component",
      "platform" => "server",
      "scenario" => nil,
      "comparable" => true,
      "name" => "server.live_vm_memory_peak",
      "label" => "Live server peak BEAM VM memory",
      "unit" => "bytes",
      "n" => 1,
      "min" => peak_total,
      "p50" => peak_total,
      "p95" => peak_total,
      "max" => peak_total,
      "mean" => peak_total,
      "stddev" => 0.0,
      "iqr" => 0.0,
      "cv_pct" => 0.0,
      "target" => nil,
      "meta" => meta
    }

    File.write!(out, JSON.encode!(metric) <> "\n", [:append])
  end
end
