defmodule Refmd.Perf.ServerBench.Helpers do
  @moduledoc false
  # Shared timing, SQL telemetry/EXPLAIN capture, scenario seeding, and metric
  # emission helpers for Layer 4 (`L4_server`) benchmarks.

  import Ecto.Query

  alias Refmd.Repo
  alias Refmd.Sync.Scopes

  def setup_scenario_workspace do
    scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> JSON.decode!()
    owner = Base.decode64!(scenario["owner"])
    member = Base.decode64!(scenario["member"])
    workspace = Base.decode64!(scenario["workspace"])

    Repo.delete_all(from(o in "objects", where: o.scope_id in ^[owner, member, workspace]))
    Repo.delete_all(from(s in "scopes", where: s.scope_id in ^[owner, member, workspace]))

    for {_, pid, _, _} <- DynamicSupervisor.which_children(Refmd.Sync.ScopeSupervisor) do
      DynamicSupervisor.terminate_child(Refmd.Sync.ScopeSupervisor, pid)
    end

    for step <- scenario["steps"], step["expect"] == "ok" do
      kind = String.to_existing_atom(step["scope"])
      id = Base.decode64!(step["id"])
      principal = if kind == :account, do: id, else: owner
      {:ok, _} = Scopes.submit(kind, id, Base.decode64!(step["submission"]), principal)
    end

    {workspace, owner, scenario}
  end

  def capture_sql_queries(fun) do
    {:ok, agent} = Agent.start_link(fn -> [] end)
    handler_id = "refmd-perf-capture-#{System.unique_integer([:positive])}"

    :telemetry.attach(
      handler_id,
      [:refmd, :repo, :query],
      fn _event, _meas, meta, pid ->
        Agent.update(pid, fn acc -> [{meta.query, meta.params} | acc] end)
      end,
      agent
    )

    try do
      res = fun.()
      queries = Agent.get(agent, &Enum.reverse/1)
      {res, queries}
    after
      :telemetry.detach(handler_id)
      Agent.stop(agent)
    end
  end

  def explain_objects_selects(captured) do
    selects =
      Enum.filter(captured, fn {sql, _params} ->
        String.starts_with?(String.upcase(String.trim(sql)), "SELECT") and
          String.contains?(sql, "objects")
      end)

    case selects do
      [] ->
        %{seq_scan: false, scan_node: "none", index_name: "none", rows_filtered: 0}

      list ->
        plans = Enum.map(list, fn {sql, params} -> explain_json(sql, params) end)
        nodes = Enum.flat_map(plans, &flatten_plan_nodes/1)
        obj_node = Enum.find(nodes, &(&1["Relation Name"] == "objects"))

        %{
          seq_scan: Enum.any?(nodes, &(&1["Node Type"] == "Seq Scan")),
          scan_node: (obj_node && obj_node["Node Type"]) || "unknown",
          index_name:
            (obj_node && obj_node["Index Name"]) || Enum.find_value(nodes, & &1["Index Name"]) ||
              "none",
          rows_filtered: Enum.sum(Enum.map(nodes, &Map.get(&1, "Rows Removed by Filter", 0)))
        }
    end
  end

  def count_sql_queries(fun) do
    counter = :counters.new(1, [:atomics])
    handler_id = "refmd-perf-sql-#{System.unique_integer([:positive])}"

    :telemetry.attach(
      handler_id,
      [:refmd, :repo, :query],
      fn _event, _meas, _meta, c -> :counters.add(c, 1, 1) end,
      counter
    )

    try do
      res = fun.()
      {res, :counters.get(counter, 1)}
    after
      :telemetry.detach(handler_id)
    end
  end

  def time_ms(fun) do
    t0 = System.monotonic_time(:nanosecond)
    fun.()
    (System.monotonic_time(:nanosecond) - t0) / 1_000_000.0
  end

  def emit(name, label, samples, target_ms, meta) do
    perspective =
      if String.starts_with?(name, "server.pg_") or name == "server.presence_non_federated",
        do: "invariant",
        else: "component"

    PerfHarness.Schema.emit_samples(
      suite: "server",
      layer: "L4_server",
      perspective: perspective,
      platform: "server",
      scenario: nil,
      name: name,
      label: label,
      samples: samples,
      target: target_ms,
      out_path: System.get_env("REFMD_PERF_OUT"),
      meta: meta
    )
  end

  def emit_scalar(name, label, unit, value, target, meta) do
    PerfHarness.Schema.emit_scalar(
      suite: "server",
      layer: "L4_server",
      perspective: "component",
      platform: "server",
      scenario: nil,
      name: name,
      label: label,
      unit: unit,
      value: value,
      target: target,
      out_path: System.get_env("REFMD_PERF_OUT"),
      meta: meta
    )
  end

  defp flatten_plan_nodes(nil), do: []

  defp flatten_plan_nodes(node) do
    [node | Enum.flat_map(Map.get(node, "Plans", []), &flatten_plan_nodes/1)]
  end

  defp explain_json(sql, params) do
    %{rows: [[plan_list]]} = Repo.query!("EXPLAIN (ANALYZE, FORMAT JSON) " <> sql, params)
    List.first(plan_list)["Plan"]
  end
end
