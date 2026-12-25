defmodule Refmd.Perf.ServerBench.Runner do
  @moduledoc false
  # Compiled Layer 4 (`L4_server`) benchmark runner for Elixir, PostgreSQL,
  # and Rustler NIFs (`native/refmd_nif`, `native/refmd_renderer`).

  alias Refmd.Perf.ServerBench.{Helpers, NifBench, PgBench, SyncBench}

  def run do
    full? = System.get_env("REFMD_PERF_MODE") == "full"
    row_count = if full?, do: 25_000, else: 5_000
    workspace_count = if full?, do: 40, else: 20

    prev_fed = Application.get_env(:refmd, Refmd.Federation)

    Application.put_env(
      :refmd,
      Refmd.Federation,
      Keyword.merge(prev_fed || [], enabled: true, server_name: "perf.local")
    )

    try do
      {workspace, account, scenario} = Helpers.setup_scenario_workspace()

      NifBench.run(scenario)
      SyncBench.run(workspace, account, scenario)
      PgBench.run(account, row_count, workspace_count)

      mem = :erlang.memory()

      Helpers.emit_scalar(
        "server.beam_memory_bytes",
        "BEAM VM memory after server benchmark suite",
        "bytes",
        mem[:total] * 1.0,
        nil,
        %{
          binary_mib: Float.round(mem[:binary] / 1_048_576, 2),
          ets_mib: Float.round(mem[:ets] / 1_048_576, 2),
          processes_mib: Float.round(mem[:processes] / 1_048_576, 2)
        }
      )
    after
      if prev_fed,
        do: Application.put_env(:refmd, Refmd.Federation, prev_fed),
        else: Application.delete_env(:refmd, Refmd.Federation)
    end
  end
end
