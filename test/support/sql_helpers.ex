defmodule Refmd.SqlHelpers do
  @moduledoc false
  # Shared SQL telemetry capture and PostgreSQL EXPLAIN helpers for tests and benchmarks.

  alias Refmd.Repo

  def capture_sql_queries(fun) do
    {:ok, agent} = Agent.start_link(fn -> [] end)
    handler_id = "refmd-sql-capture-#{System.unique_integer([:positive])}"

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
    handler_id = "refmd-sql-count-#{System.unique_integer([:positive])}"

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

  defp flatten_plan_nodes(nil), do: []

  defp flatten_plan_nodes(node) do
    [node | Enum.flat_map(Map.get(node, "Plans", []), &flatten_plan_nodes/1)]
  end

  defp explain_json(sql, params) do
    %{rows: [[plan_list]]} = Repo.query!("EXPLAIN (ANALYZE, FORMAT JSON) " <> sql, params)
    List.first(plan_list)["Plan"]
  end
end
