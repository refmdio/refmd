# Samples the resource use of a running server node during a measurement:
# from when the file START_FILE appears, if given, until STOP_FILE appears,
# then prints a summary:
#
#     elixir --sname stats test/perf/stats.exs refmd_perf@HOST STOP_FILE [START_FILE]
#
# Every 500 ms it records scheduler utilization, the VM's memory, and the
# memory and message queues of scope servers and channel processes.

[node_name, stop_file | start] = System.argv()
node = String.to_atom(node_name)
true = Node.connect(node)

for start_file <- start do
  wait = fn wait ->
    unless File.exists?(start_file),
      do:
        (
          Process.sleep(100)
          wait.(wait)
        )
  end

  wait.(wait)
end

# Only module functions run on the server node; this script's own functions
# do not exist there.
call = fn module, function, args -> :erpc.call(node, module, function, args) end

kind_of = fn info ->
  initial = get_in(info, [:dictionary, :"$initial_call"])

  case initial do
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

sample = fn ->
  processes =
    for pid <- call.(:erlang, :processes, []),
        info =
          call.(:erlang, :process_info, [
            pid,
            [:memory, :message_queue_len, :dictionary, :reductions, :initial_call]
          ]),
        info != :undefined do
      {kind_of.(info), info[:memory], info[:message_queue_len], info[:reductions]}
    end

  by_kind =
    processes
    |> Enum.group_by(&elem(&1, 0))
    |> Map.new(fn {kind, list} ->
      {kind,
       %{
         count: length(list),
         memory: Enum.sum(Enum.map(list, &elem(&1, 1))),
         max_memory: Enum.max(Enum.map(list, &elem(&1, 1))),
         max_queue: Enum.max(Enum.map(list, &elem(&1, 2))),
         reductions: Enum.sum(Enum.map(list, &elem(&1, 3)))
       }}
    end)

  %{memory: call.(:erlang, :memory, []), kinds: by_kind}
end

# scheduler:utilization/1 enables wall-time accounting for its own call,
# which lasts the sampling second.
utilization = fn -> call.(:scheduler, :utilization, [1]) end

loop = fn loop, samples ->
  if File.exists?(stop_file) do
    Enum.reverse(samples)
  else
    usage = utilization.()

    total =
      Enum.find_value(usage, 0.0, fn
        {:total, value, _} -> value
        _ -> nil
      end)

    loop.(loop, [{total, sample.()} | samples])
  end
end

samples = loop.(loop, [])
busy = Enum.map(samples, &elem(&1, 0))
mb = fn bytes -> Float.round(bytes / 1_048_576, 1) end

IO.puts("samples: #{length(samples)}, one per second or so")

IO.puts(
  "scheduler utilization (all schedulers): mean #{Float.round(Enum.sum(busy) / max(length(busy), 1) * 100, 1)}%, " <>
    "max #{Float.round(Enum.max(busy, fn -> 0.0 end) * 100, 1)}% of #{call.(:erlang, :system_info, [:schedulers_online])} schedulers"
)

peak = fn key -> samples |> Enum.map(fn {_, s} -> s.memory[key] end) |> Enum.max() end

IO.puts(
  "VM memory peak: total #{mb.(peak.(:total))} MiB, processes #{mb.(peak.(:processes))} MiB, binary #{mb.(peak.(:binary))} MiB, ets #{mb.(peak.(:ets))} MiB"
)

for kind <- [:scope_server, :channel, :socket, :connection] do
  stats = samples |> Enum.map(fn {_, s} -> s.kinds[kind] end) |> Enum.reject(&is_nil/1)

  if stats != [] do
    IO.puts(
      "#{kind}: up to #{Enum.max(Enum.map(stats, & &1.count))} processes, " <>
        "peak total #{mb.(Enum.max(Enum.map(stats, & &1.memory)))} MiB, " <>
        "peak per process #{mb.(Enum.max(Enum.map(stats, & &1.max_memory)))} MiB, " <>
        "longest message queue #{Enum.max(Enum.map(stats, & &1.max_queue))}"
    )
  end
end

# Work done between the first and the last sample, by kind of process. Each
# sample's reductions are summed over the processes alive then.
reductions = fn kind, sample -> get_in(sample, [:kinds, kind, :reductions]) || 0 end
{_, first} = List.first(samples)
{_, last} = List.last(samples)

total_reductions =
  Enum.sum(
    for kind <- [:scope_server, :channel, :socket, :connection, :other],
        do: reductions.(kind, last) - reductions.(kind, first)
  )

for kind <- [:scope_server, :channel, :socket, :connection, :other] do
  delta = reductions.(kind, last) - reductions.(kind, first)

  if delta > 0 do
    IO.puts(
      "reductions by #{kind}: #{delta} (#{Float.round(delta / max(total_reductions, 1) * 100, 1)}%)"
    )
  end
end
