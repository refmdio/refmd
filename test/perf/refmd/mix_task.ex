defmodule Mix.Tasks.Refmd.Perf do
  @shortdoc "Runs RefMD 4-layer performance benchmarks, regression diffs, and cross-platform parity"
  @moduledoc false

  use Mix.Task

  alias PerfHarness.{Compare, Report}
  alias Refmd.Perf.{Coverage, Suites}

  @results_dir "tmp/perf"

  @refmd_parity_pairs [
    {"L3_e2e", "desktop", "web", "Desktop (Live Phoenix Window)", "Web (Live Phoenix Chromium)"},
    {"L1_core", "native", "wasm", "Native (x86_64 SQLCipher)", "WASM (Browser Worker OPFS)"}
  ]

  @refmd_workload_keys ~w(
    docs rows bytes nodes edges slides days queued concurrency line_bytes
    writers threads versions plugins pdf_bytes wasm_bytes db_bytes big_bytes deck_bytes batch
  )

  @impl true
  def run(args) do
    case args do
      ["run" | rest] -> run_benchmarks(rest)
      ["compare", before_ref, after_ref | rest] -> compare_runs(before_ref, after_ref, rest)
      ["parity", ref] -> show_parity(ref)
      ["coverage", ref] -> show_coverage(ref)
      ["list"] -> list_runs()
      ["clean"] -> clean_artifacts()
      _ -> print_usage()
    end
  end

  defp print_usage do
    Mix.shell().info("""
    Usage:
      mix refmd.perf run [--suite #{Enum.join(Suites.valid_suites(), "|")}] [--quick|--full] [--save <name>] [--fail-on-target] [--verbose]
      mix refmd.perf parity <snapshot>
      mix refmd.perf coverage <snapshot>
      mix refmd.perf compare <before> <after> [--suite <s1,s2>] [--threshold <pct>] [--min-delta-ms <ms>] [--allow-mismatch] [--fail-on-regression] [--fail-on-target]
      mix refmd.perf list
      mix refmd.perf clean
    """)
  end

  defp run_benchmarks(args) do
    {opts, _rest, invalid} =
      OptionParser.parse(args,
        strict: [
          suite: :string,
          quick: :boolean,
          full: :boolean,
          save: :string,
          verbose: :boolean,
          fail_on_target: :boolean
        ]
      )

    if invalid != [], do: Mix.raise("Unknown options: #{inspect(invalid)}")

    suite_arg = Keyword.get(opts, :suite, "all")

    unless suite_arg in Suites.valid_suites() do
      Mix.raise(
        "Invalid --suite #{inspect(suite_arg)}. Expected one of: #{Enum.join(Suites.valid_suites(), ", ")}"
      )
    end

    mode = if Keyword.get(opts, :full, false), do: "full", else: "quick"
    verbose = Keyword.get(opts, :verbose, false)
    save_name = Keyword.get(opts, :save, "latest")
    fail_on_target = Keyword.get(opts, :fail_on_target, false)
    suites = Suites.expand_suite(suite_arg)

    File.mkdir_p!(@results_dir)

    jsonl_path =
      Path.expand(Path.join(@results_dir, ".run-#{System.unique_integer([:positive])}.jsonl"))

    File.write!(jsonl_path, "")

    try do
      Mix.shell().info("==> RefMD Perf Run (mode=#{mode}, suites=#{Enum.join(suites, ",")})")
      env = [{"REFMD_PERF_OUT", jsonl_path}, {"REFMD_PERF_MODE", mode}]

      Enum.each(suites, fn suite -> Suites.run(suite, mode, env, verbose) end)

      metrics =
        jsonl_path
        |> File.read!()
        |> String.split("\n", trim: true)
        |> Enum.map(&JSON.decode!/1)

      check_duplicate_metrics!(metrics)

      snapshot = %{
        "schema_version" => 3,
        "name" => save_name,
        "mode" => mode,
        "suites" => suites,
        "recorded_at" => DateTime.utc_now() |> DateTime.to_iso8601(),
        "git_sha" => git_sha(),
        "git_dirty" => git_dirty?(),
        "host" => host_info(),
        "metrics" => metrics
      }

      out_path = resolve_save_path(save_name)
      File.mkdir_p!(Path.dirname(out_path))
      File.write!(out_path, JSON.encode!(snapshot) <> "\n")

      Mix.shell().info("\n" <> Report.format_summary(snapshot))

      if has_parity_pairs?(metrics) do
        Mix.shell().info("\n" <> Report.format_parity(snapshot, save_name, @refmd_parity_pairs))
      end

      case Coverage.verify(snapshot, snapshot_path: out_path) do
        {:ok, cov} ->
          Mix.shell().info("\n" <> cov.text)

        {:error, cov} ->
          Mix.shell().error("\n" <> cov.text)
          Mix.raise("Coverage Ledger verification failed (#{length(cov.failures)} gap(s))")
      end

      Mix.shell().info("\nSaved #{length(metrics)} metrics to #{out_path}")

      if fail_on_target do
        breaches = Enum.filter(metrics, &Compare.target_breached?/1)

        if breaches != [] do
          names = Enum.map_join(breaches, ", ", & &1["name"])
          Mix.raise("Performance target breached (#{length(breaches)}): #{names}")
        end
      end
    after
      File.rm(jsonl_path)
    end
  end

  defp show_parity(ref) do
    snapshot = ref |> resolve_read_path() |> File.read!() |> JSON.decode!()
    Mix.shell().info(Report.format_parity(snapshot, ref, @refmd_parity_pairs))
  end

  defp show_coverage(ref) do
    path = resolve_read_path(ref)
    snapshot = path |> File.read!() |> JSON.decode!()

    case Coverage.verify(snapshot, snapshot_path: path) do
      {:ok, cov} ->
        Mix.shell().info(cov.text)

      {:error, cov} ->
        Mix.shell().error(cov.text)
        Mix.raise("Coverage Ledger verification failed")
    end
  end

  defp compare_runs(before_ref, after_ref, args) do
    {opts, _, invalid} =
      OptionParser.parse(args,
        strict: [
          suite: :string,
          threshold: :float,
          min_delta_ms: :float,
          allow_mismatch: :boolean,
          fail_on_regression: :boolean,
          fail_on_target: :boolean
        ]
      )

    if invalid != [], do: Mix.raise("Unknown options: #{inspect(invalid)}")

    before_data = before_ref |> resolve_read_path() |> File.read!() |> JSON.decode!()
    after_data = after_ref |> resolve_read_path() |> File.read!() |> JSON.decode!()

    suites_opt =
      case Keyword.get(opts, :suite) do
        nil -> nil
        s -> String.split(s, ",", trim: true)
      end

    compare_opts = [
      title: "RefMD Perf Comparison",
      threshold: Keyword.get(opts, :threshold, 10.0),
      min_delta_ms: Keyword.get(opts, :min_delta_ms, 0.05),
      allow_mismatch: Keyword.get(opts, :allow_mismatch, false),
      suites: suites_opt,
      workload_keys: @refmd_workload_keys,
      meta_rules: refmd_meta_rules()
    ]

    case Compare.compare(before_data, after_data, before_ref, after_ref, compare_opts) do
      {:error, reason} ->
        Mix.raise(reason)

      {:ok, %{summary: summary, text: text}} ->
        Mix.shell().info(text)

        if summary.unit_mismatches > 0 do
          Mix.raise("Unit mismatch detected across #{summary.unit_mismatches} metric(s)")
        end

        if summary.mismatches > 0 and not Keyword.get(opts, :allow_mismatch, false) do
          Mix.raise(
            "Workload parameters changed across #{summary.mismatches} metric(s). Pass --allow-mismatch to compare anyway."
          )
        end

        if Keyword.get(opts, :fail_on_regression, false) and summary.regressed > 0 do
          Mix.raise(
            "Performance regression gate failed: #{summary.regressed} metric(s) regressed"
          )
        end

        if Keyword.get(opts, :fail_on_target, false) and summary.target_breaches > 0 do
          Mix.raise(
            "Performance target gate failed: #{summary.target_breaches} metric(s) over target"
          )
        end
    end
  end

  defp list_runs do
    if File.dir?(@results_dir) do
      files =
        @results_dir
        |> File.ls!()
        |> Enum.filter(&String.ends_with?(&1, ".json"))
        |> Enum.sort()

      if files == [] do
        Mix.shell().info("No saved runs in #{@results_dir}/")
      else
        Enum.each(files, fn file ->
          path = Path.join(@results_dir, file)
          data = path |> File.read!() |> JSON.decode!()
          count = length(data["metrics"] || [])
          dirty = if data["git_dirty"], do: "+dirty", else: ""

          Mix.shell().info(
            "#{String.pad_trailing(Path.rootname(file), 24)} " <>
              "mode=#{String.pad_trailing(data["mode"] || "?", 6)} " <>
              "sha=#{data["git_sha"] || "?"}#{dirty} " <>
              "metrics=#{String.pad_leading(Integer.to_string(count), 3)} " <>
              "at=#{data["recorded_at"] || "?"}"
          )
        end)
      end
    else
      Mix.shell().info("No saved runs in #{@results_dir}/")
    end
  end

  @doc false
  @spec clean_dir(Path.t()) :: non_neg_integer()
  def clean_dir(dir) do
    if File.dir?(dir) do
      dir
      |> File.ls!()
      |> Enum.reject(&(&1 == ".gitkeep"))
      |> Enum.reduce(0, fn entry, count ->
        File.rm_rf!(Path.join(dir, entry))
        count + 1
      end)
    else
      0
    end
  end

  defp clean_artifacts do
    removed = clean_dir(@results_dir)

    if removed == 0 do
      Mix.shell().info("#{@results_dir}/ is already clean.")
    else
      Mix.shell().info("Removed #{removed} artifact(s) from #{@results_dir}/.")
    end
  end

  defp has_parity_pairs?(metrics) do
    Enum.any?(@refmd_parity_pairs, fn {layer, left_plat, right_plat, _, _} ->
      metrics
      |> Enum.filter(
        &(&1["layer"] == layer and is_binary(&1["scenario"]) and &1["scenario"] != "")
      )
      |> Enum.group_by(& &1["scenario"])
      |> Enum.any?(fn {_s, ms} ->
        Enum.any?(ms, &(&1["platform"] == left_plat)) and
          Enum.any?(ms, &(&1["platform"] == right_plat))
      end)
    end)
  end

  defp check_duplicate_metrics!(metrics) do
    dups =
      metrics
      |> Enum.frequencies_by(& &1["name"])
      |> Enum.filter(fn {_name, count} -> count > 1 end)

    if dups != [] do
      desc = Enum.map_join(dups, ", ", fn {name, count} -> "#{name} (#{count}x)" end)
      Mix.raise("Duplicate metric names emitted in a single run: #{desc}")
    end
  end

  defp refmd_meta_rules do
    %{
      regressed?: fn b, a ->
        (b["seq_scan"] == false and a["seq_scan"] == true) or
          (b["full_table_scan"] == false and a["full_table_scan"] == true) or
          (is_number(b["sql_queries"]) and is_number(a["sql_queries"]) and
             a["sql_queries"] > b["sql_queries"]) or
          (is_number(b["rows_filtered"]) and is_number(a["rows_filtered"]) and
             a["rows_filtered"] > b["rows_filtered"] + 100)
      end,
      improved?: fn b, a ->
        (b["seq_scan"] == true and a["seq_scan"] == false) or
          (b["full_table_scan"] == true and a["full_table_scan"] == false) or
          (is_number(b["sql_queries"]) and is_number(a["sql_queries"]) and
             a["sql_queries"] < b["sql_queries"])
      end,
      diff_summary: fn b_meta, a_meta ->
        ~w(sql_queries seq_scan full_table_scan index_name rows_filtered scaling_ratio rss_mib)
        |> Enum.flat_map(fn key ->
          case {Map.get(b_meta, key), Map.get(a_meta, key)} do
            {nil, nil} -> []
            {bv, av} when bv == av -> ["#{key}=#{av}"]
            {bv, av} -> ["#{key}: #{bv}->#{av}"]
          end
        end)
        |> Enum.join(", ")
      end
    }
  end

  defp resolve_save_path(name) do
    if String.contains?(name, "/") or String.ends_with?(name, ".json"),
      do: name,
      else: Path.join(@results_dir, "#{name}.json")
  end

  defp resolve_read_path(ref) do
    cond do
      File.exists?(ref) ->
        ref

      File.exists?(Path.join(@results_dir, "#{ref}.json")) ->
        Path.join(@results_dir, "#{ref}.json")

      true ->
        Mix.raise("Perf snapshot not found: #{ref}")
    end
  end

  defp git_sha do
    case System.cmd("git", ["rev-parse", "--short=10", "HEAD"], stderr_to_stdout: true) do
      {out, 0} -> String.trim(out)
      _ -> "unknown"
    end
  end

  defp git_dirty? do
    case System.cmd("git", ["status", "--porcelain"], stderr_to_stdout: true) do
      {out, 0} -> String.trim(out) != ""
      _ -> false
    end
  end

  defp host_info do
    %{
      "schedulers" => System.schedulers_online(),
      "os" => inspect(:os.type()),
      "cpu" => read_cpu_model(),
      "elixir" => System.version(),
      "otp" => to_string(:erlang.system_info(:otp_release)),
      "rustc" => cmd_stdout("rustc", ["--version"])
    }
  end

  defp read_cpu_model do
    case File.read("/proc/cpuinfo") do
      {:ok, content} ->
        content
        |> String.split("\n")
        |> Enum.find_value("unknown", fn line ->
          if String.starts_with?(line, "model name") do
            line |> String.split(":", parts: 2) |> List.last() |> String.trim()
          end
        end)

      _ ->
        "unknown"
    end
  end

  defp cmd_stdout(cmd, args) do
    case System.cmd(cmd, args, stderr_to_stdout: true) do
      {out, 0} -> String.trim(out)
      _ -> "unknown"
    end
  end
end
