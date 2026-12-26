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

  defdelegate capture_sql_queries(fun), to: Refmd.SqlHelpers
  defdelegate explain_objects_selects(captured), to: Refmd.SqlHelpers
  defdelegate count_sql_queries(fun), to: Refmd.SqlHelpers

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
end
