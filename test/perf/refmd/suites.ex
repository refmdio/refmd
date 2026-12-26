defmodule Refmd.Perf.Suites do
  @moduledoc false
  # Registry and executor for all 15 RefMD performance suites across all 4 layers:
  # - L1_core       : engine, web-wasm, git-sync, markdown, model, plugins-core, nvim-worker
  # - L2_ui_plugins : ui, plugins, nvim
  # - L3_e2e        : web, live-sync, e2e-desktop, e2e-web
  # - L4_server     : server

  alias PerfHarness.{Bundles, Report}
  alias Refmd.Perf.ServerProcess

  @all_suites ~w(
    engine web-wasm git-sync markdown model plugins-core nvim-worker
    ui plugins nvim
    server web live-sync e2e-desktop e2e-web
  )

  @valid_suites @all_suites ++ ~w(e2e all)

  def all_suites, do: @all_suites
  def valid_suites, do: @valid_suites

  def expand_suite("all"), do: @all_suites
  def expand_suite("e2e"), do: ~w(e2e-desktop e2e-web)
  def expand_suite(single) when single in @all_suites, do: [single]

  # ---- Layer 1: Native Rust Library Crates (`--test perf`) ----

  def run("engine", mode, env, verbose) do
    Mix.shell().info("\n[L1_core / engine] Running Native Rust engine benchmarks (#{mode})...")

    tests =
      if mode == "full" do
        [
          "hotpaths::engine_hotpaths_baseline",
          "bva::bva_hot_doc_cache_cap_cliff",
          "bva::bva_compact_updates_cliff",
          "bva::bva_search_index_byte_budget_cliff",
          "bva::bva_document_equivalence_classes",
          "scale::search_ten_thousand_documents",
          "scale::taking_in_remote_edits",
          "scale::uncached_document_of_100_kib",
          "scale::workspace_of_ten_thousand_resources",
          "scale::reopen_twenty_thousand_objects"
        ]
      else
        [
          "hotpaths::engine_hotpaths_baseline",
          "bva::bva_hot_doc_cache_cap_cliff",
          "bva::bva_compact_updates_cliff",
          "bva::bva_search_index_byte_budget_cliff",
          "bva::bva_document_equivalence_classes",
          "scale::workspace_of_ten_thousand_resources",
          "scale::reopen_twenty_thousand_objects"
        ]
      end

    Enum.each(tests, fn test_name ->
      ServerProcess.cmd!(
        "cargo",
        [
          "test",
          "-p",
          "refmd-engine",
          "--features",
          "test-support",
          "--release",
          "--test",
          "perf",
          test_name,
          "--",
          "--ignored",
          "--exact",
          "--nocapture",
          "--test-threads",
          "1"
        ],
        env,
        verbose
      )
    end)
  end

  def run("web-wasm", mode, env, verbose) do
    Mix.shell().info(
      "\n[L1_core / web-wasm] Running WASM + OPFS engine benchmarks in headless Chromium worker (#{mode})..."
    )

    runner = find_wasm_bindgen_test_runner() || Mix.raise("wasm-bindgen-test-runner not found")
    chromedriver = System.find_executable("chromedriver") || Mix.raise("chromedriver not found")

    wasm_env =
      env ++
        [
          {"CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER", runner},
          {"CHROMEDRIVER", chromedriver}
        ]

    {output, status} =
      System.cmd(
        "cargo",
        [
          "test",
          "-p",
          "refmd-engine",
          "--target",
          "wasm32-unknown-unknown",
          "--release",
          "--test",
          "web_perf",
          "--",
          "--nocapture"
        ],
        env: wasm_env,
        stderr_to_stdout: true
      )

    if verbose or status != 0, do: IO.puts(output)
    if status != 0, do: Mix.raise("WASM/OPFS benchmark failed (#{status})")

    jsonl_path = Map.new(env)["REFMD_PERF_OUT"]

    emitted =
      output
      |> String.split("\n")
      |> Enum.reduce(0, fn line, count ->
        case String.split(line, "[perf-json] ", parts: 2) do
          [_, json_str] ->
            trimmed = String.trim(json_str)
            m = JSON.decode!(trimmed)
            File.write!(jsonl_path, trimmed <> "\n", [:append])

            Mix.shell().info(
              "  [perf] #{String.pad_trailing(m["name"], 44)} p50=#{Report.fmt_val(m["p50"], m["unit"] || "ms")}"
            )

            count + 1

          _ ->
            count
        end
      end)

    if emitted == 0 do
      Mix.raise("web-wasm suite completed with 0 [perf-json] metrics emitted")
    end
  end

  def run("git-sync", mode, env, verbose),
    do: run_crate_perf!("L1_core", "git-sync", "refmd-git", mode, env, verbose)

  def run("markdown", mode, env, verbose),
    do: run_crate_perf!("L1_core", "markdown", "refmd-markdown", mode, env, verbose)

  def run("model", mode, env, verbose),
    do: run_crate_perf!("L1_core", "model", "refmd-model", mode, env, verbose)

  def run("plugins-core", mode, env, verbose),
    do: run_crate_perf!("L1_core", "plugins-core", "refmd-plugins", mode, env, verbose)

  def run("nvim-worker", mode, env, verbose) do
    Mix.shell().info("\n[L1_core / nvim-worker] Running refmd-nvim benchmarks (#{mode})...")

    ServerProcess.cmd!(
      "cargo",
      [
        "test",
        "-p",
        "refmd-nvim",
        "--features",
        "vfs",
        "--release",
        "--test",
        "perf",
        "--",
        "--ignored",
        "--nocapture",
        "--test-threads",
        "1"
      ],
      env,
      verbose
    )
  end

  # ---- Layer 2: App UI, Official Plugins, Neovim WASI ----

  def run("ui", mode, env, verbose) do
    Mix.shell().info(
      "\n[L2_ui_plugins / ui] Running headless GPUI UI, Markdown & Settings benchmarks (#{mode})..."
    )

    run_app_lib_bench!("perf::bench::ui::", env, verbose)
  end

  def run("plugins", mode, env, verbose) do
    Mix.shell().info(
      "\n[L2_ui_plugins / plugins] Running official plugin benchmarks (#{mode})..."
    )

    run_app_lib_bench!("perf::bench::plugins::", env, verbose)
  end

  def run("nvim", mode, env, verbose) do
    Mix.shell().info(
      "\n[L2_ui_plugins / nvim] Running Desktop Neovim WASI benchmarks (#{mode})..."
    )

    run_app_lib_bench!("perf::bench::nvim::", env, verbose)
  end

  # ---- Layer 4: Elixir / PostgreSQL / Rustler NIF ----

  def run("server", mode, env, verbose) do
    Mix.shell().info(
      "\n[L4_server / server] Running Elixir/PostgreSQL/NIF benchmarks (#{mode})..."
    )

    ServerProcess.cmd!(
      "mix",
      [
        "do",
        "run",
        "--no-start",
        ServerProcess.env_script(),
        "+",
        "ecto.create",
        "--quiet",
        "+",
        "ecto.migrate",
        "--quiet",
        "+",
        "run",
        "-e",
        "Refmd.Perf.ServerBench.Runner.run()"
      ],
      [{"MIX_ENV", "test"} | env],
      verbose
    )
  end

  # ---- Layer 3: Static Web Bundle Budgets ----

  def run("web", mode, env, _verbose) do
    Mix.shell().info(
      "\n[L3_e2e / web] Measuring production Web asset bundle budgets (#{mode})..."
    )

    jsonl_path = Map.new(env)["REFMD_PERF_OUT"]

    case Bundles.measure_directory("priv/static/rekindle",
           suite: "web",
           name: "web.bundle_initial_download_gz",
           label:
             "Production Web eager boot assets compressed (excl. git/nvim workers, SLO <= 10 MiB)",
           target_bytes: 10 * 1_048_576,
           exclude_substrings: ["workers/git", "workers/nvim"],
           out_path: jsonl_path
         ) do
      :missing ->
        Mix.raise(
          "Production Web bundle missing at priv/static/rekindle. Build with `mix rekindle.build web --release`."
        )

      _ ->
        :ok
    end

    Bundles.measure_directory("priv/static/plugins/web",
      suite: "web",
      name: "web.bundle_official_plugins_gz",
      label: "Official Web plugins total gzipped WASM (lazy-fetched)",
      out_path: jsonl_path
    )
  end

  # ---- Layer 3: Live WebSocket Multi-Client Sync ----

  def run("live-sync", mode, env, verbose) do
    Mix.shell().info(
      "\n[L3_e2e / live-sync] Running live WebSocket multi-client sync benchmarks (#{mode})..."
    )

    port = ServerProcess.allocate_ephemeral_port!()
    server_handle = ServerProcess.start!(port, verbose)

    tokens_path =
      Path.expand(Path.join("tmp/perf", ".live-tokens-#{System.unique_integer([:positive])}.txt"))

    token_count = if mode == "full", do: 60, else: 16

    try do
      {tokens_out, 0} =
        System.cmd(
          "mix",
          [
            "do",
            "run",
            "--no-start",
            ServerProcess.env_script(),
            "+",
            "run",
            "test/perf/refmd/scripts/tokens.exs",
            Integer.to_string(token_count)
          ],
          env: [{"MIX_ENV", "test"}, {"PORT", Integer.to_string(port)}],
          stderr_to_stdout: true
        )

      tokens =
        tokens_out
        |> String.split("\n", trim: true)
        |> Enum.filter(&Regex.match?(~r/^[A-Za-z0-9._-]{20,}$/, &1))
        |> Enum.take(-token_count)

      if length(tokens) < token_count do
        Mix.raise("Failed to generate live-sync socket tokens:\n#{tokens_out}")
      end

      File.write!(tokens_path, Enum.join(tokens, "\n") <> "\n")

      live_env =
        env ++
          [
            {"REFMD_PERF_SERVER", "http://127.0.0.1:#{port}"},
            {"REFMD_PERF_TOKENS", tokens_path}
          ]

      live_tests = [
        "edits_and_opening_through_a_server",
        "key_replacement_through_a_server",
        "fifty_members_ten_editors_through_a_server"
      ]

      Enum.each(live_tests, fn test_name ->
        ServerProcess.cmd!(
          "cargo",
          [
            "test",
            "-p",
            "refmd-engine",
            "--features",
            "test-support",
            "--release",
            "--test",
            "live_sync_perf",
            test_name,
            "--",
            "--ignored",
            "--exact",
            "--nocapture",
            "--test-threads",
            "1"
          ],
          live_env,
          verbose
        )
      end)
    after
      File.rm(tokens_path)
      ServerProcess.stop(server_handle)
    end
  end

  # ---- Layer 3 E2E: Native Desktop against REAL Ephemeral Phoenix Server ----

  def run("e2e-desktop", mode, env, verbose) do
    Mix.shell().info(
      "\n[L3_e2e / e2e-desktop] Building isolated desktop perf-harness & running live-server E2E (#{mode})..."
    )

    desktop_bin = ServerProcess.build_isolated_desktop!(env, verbose)
    plugin_dir = ServerProcess.prepare_desktop_plugins!()
    port = ServerProcess.allocate_ephemeral_port!()
    server_handle = ServerProcess.start!(port, verbose)

    try do
      desktop_env =
        env ++
          [
            {"MIX_ENV", "test"},
            {"PORT", Integer.to_string(port)},
            {"REFMD_PERF_E2E_TARGETS", "desktop"},
            {"REFMD_PERF_SERVER_PORT", Integer.to_string(port)},
            {"REFMD_PERF_DESKTOP_BIN", desktop_bin},
            {"REFMD_PERF_PLUGIN_DIR", plugin_dir}
          ]

      ServerProcess.cmd!(
        "mix",
        [
          "do",
          "run",
          "--no-start",
          ServerProcess.env_script(),
          "+",
          "run",
          "-e",
          "Refmd.Perf.E2E.Runner.run()"
        ],
        desktop_env,
        verbose
      )
    after
      ServerProcess.stop(server_handle)
    end
  end

  # ---- Layer 3 E2E: Isolated Web Perf Bundle in Chromium via Playwright ----

  def run("e2e-web", mode, env, verbose) do
    Mix.shell().info(
      "\n[L3_e2e / e2e-web] Building isolated web perf-harness & running Chromium E2E (#{mode})..."
    )

    public_dir = ServerProcess.build_isolated_web!(verbose)
    port = ServerProcess.allocate_ephemeral_port!()
    server_handle = ServerProcess.start!(port, verbose, public_dir: public_dir)

    try do
      web_env =
        env ++
          [
            {"MIX_ENV", "test"},
            {"PORT", Integer.to_string(port)},
            {"REFMD_PERF_WEB_PUBLIC_DIR", public_dir},
            {"REFMD_PERF_E2E_TARGETS", "web"},
            {"REFMD_PERF_SERVER_PORT", Integer.to_string(port)}
          ]

      ServerProcess.cmd!(
        "mix",
        [
          "do",
          "run",
          "--no-start",
          ServerProcess.env_script(),
          "+",
          "run",
          "-e",
          "Refmd.Perf.E2E.Runner.run()"
        ],
        web_env,
        verbose
      )
    after
      ServerProcess.stop(server_handle)
    end
  end

  # ---- Helpers ----

  defp run_crate_perf!(layer, suite, pkg, mode, env, verbose) do
    Mix.shell().info("\n[#{layer} / #{suite}] Running #{pkg} benchmarks (#{mode})...")

    ServerProcess.cmd!(
      "cargo",
      [
        "test",
        "-p",
        pkg,
        "--release",
        "--test",
        "perf",
        "--",
        "--ignored",
        "--nocapture",
        "--test-threads",
        "1"
      ],
      env,
      verbose
    )
  end

  defp run_app_lib_bench!(filter, env, verbose) do
    ServerProcess.cmd!(
      "cargo",
      [
        "test",
        "-p",
        "refmd-app",
        "--features",
        "desktop",
        "--release",
        "--lib",
        filter,
        "--",
        "--ignored",
        "--nocapture",
        "--test-threads",
        "1"
      ],
      env,
      verbose
    )
  end

  defp find_wasm_bindgen_test_runner do
    rekindle_runners =
      Path.wildcard(
        Path.expand("~/.cache/rekindle/tools/wasm-bindgen/*/bin/wasm-bindgen-test-runner")
      )
      |> Enum.sort(:desc)

    List.first(rekindle_runners) || System.find_executable("wasm-bindgen-test-runner")
  end
end
