defmodule Mix.Tasks.Refmd.Coverage do
  @shortdoc "Runs empirical Elixir (:cover) and Rust (LLVM) test coverage scrutiny"
  @moduledoc """
  Unified Elixir-driven coverage audit across Elixir and core Rust crates without
  Node or external third-party test runners.

      mix refmd.coverage              # Elixir line coverage summary + uncovered hotspots
      mix refmd.coverage --rust       # Rust LLVM source-based coverage summary
      mix refmd.coverage --all        # Run both Elixir and Rust coverage reports
      mix refmd.coverage --min 80.0   # Fail if Elixir total line coverage is below threshold
  """

  use Mix.Task

  @switches [
    elixir: :boolean,
    rust: :boolean,
    all: :boolean,
    skip_run: :boolean,
    min: :float,
    top: :integer
  ]

  @rust_ignore_regex "(\\.cargo/|/rustc/|/target/|tmp/coverage/|/native/|/tests/|/testing\\.rs$|/fuzz\\.rs$|tests\\.rs$|_tests\\.rs$|test/perf/)"

  @impl true
  def run(args) do
    {opts, _rest, invalid} = OptionParser.parse(args, strict: @switches)

    if invalid != [] do
      Mix.raise("Invalid options for mix refmd.coverage: #{inspect(invalid)}")
    end

    run_all? = Keyword.get(opts, :all, false)
    run_rust? = run_all? or Keyword.get(opts, :rust, false)
    run_elixir? = run_all? or Keyword.get(opts, :elixir, not run_rust?)
    skip_run? = Keyword.get(opts, :skip_run, false)
    top_n = Keyword.get(opts, :top, 30)

    if run_elixir? do
      report_elixir!(skip_run?, Keyword.get(opts, :min), top_n)
    end

    if run_rust? do
      report_rust!(skip_run?)
    end
  end

  defp report_elixir!(skip_run?, min_pct, top_n) do
    unless skip_run? do
      File.rm_rf!("cover")
      Mix.Task.reenable("test")
      Mix.Task.run("test", ["--cover", "--exclude", "rust"])
    end

    html_files = Path.wildcard("cover/Elixir.*.html")

    if html_files == [] do
      Mix.raise("No cover/Elixir.*.html files found. Run without --skip-run first.")
    end

    ignore_patterns =
      Mix.Project.config()
      |> Keyword.get(:test_coverage, [])
      |> Keyword.get(:ignore_modules, [])

    rows =
      html_files
      |> Enum.map(fn path ->
        module =
          path
          |> Path.basename(".html")
          |> String.replace_prefix("Elixir.", "")

        {module, path}
      end)
      |> Enum.reject(fn {module, _path} -> ignored_module?(module, ignore_patterns) end)
      |> Enum.map(fn {module, path} ->
        body = File.read!(path)
        hits = length(Regex.scan(~r/<tr class=['"]hit['"]>/, body))
        misses = length(Regex.scan(~r/<tr class=['"]miss['"]>/, body))
        total = hits + misses
        pct = if total == 0, do: 100.0, else: hits * 100.0 / total
        {module, hits, misses, total, pct}
      end)

    {covered_sum, total_sum} =
      Enum.reduce(rows, {0, 0}, fn {_m, hits, _misses, total, _pct}, {acc_h, acc_t} ->
        {acc_h + hits, acc_t + total}
      end)

    overall_pct = if total_sum == 0, do: 100.0, else: covered_sum * 100.0 / total_sum

    Mix.shell().info("")

    Mix.shell().info(
      "=== Elixir Production Coverage: #{format_pct(overall_pct)}% (#{covered_sum}/#{total_sum} lines across #{length(rows)} modules) ==="
    )

    hotspots =
      rows
      |> Enum.filter(fn {_m, _h, misses, _t, _pct} -> misses > 0 end)
      |> Enum.sort_by(fn {m, _h, misses, _t, pct} -> {Float.round(pct, 2), -misses, m} end)
      |> Enum.take(top_n)

    if hotspots != [] do
      Mix.shell().info("Lowest-covered Elixir modules (top #{length(hotspots)}):")

      Enum.each(hotspots, fn {module, hits, misses, total, pct} ->
        Mix.shell().info(
          "  #{String.pad_leading(format_pct(pct) <> "%", 7)}  " <>
            "#{String.pad_leading("#{hits}/#{total}", 9)}  " <>
            "(miss #{String.pad_leading(Integer.to_string(misses), 3)})  #{module}"
        )
      end)
    end

    if is_number(min_pct) and overall_pct + 1.0e-6 < min_pct do
      Mix.raise(
        "Elixir coverage #{format_pct(overall_pct)}% is below required minimum #{format_pct(min_pct)}%"
      )
    end
  end

  defp report_rust!(skip_run?) do
    profdata_bin = System.find_executable("llvm-profdata")
    cov_bin = System.find_executable("llvm-cov")

    if is_nil(profdata_bin) or is_nil(cov_bin) do
      Mix.raise("llvm-profdata and llvm-cov are required for --rust coverage scrutiny")
    end

    cov_dir = Path.expand("tmp/coverage/rust")
    profdata_path = Path.join(cov_dir, "merged.profdata")

    unless skip_run? do
      File.rm_rf!(cov_dir)
      File.mkdir_p!(cov_dir)

      Mix.shell().info("Running instrumented Rust workspace tests...")

      env = [
        {"CARGO_TARGET_DIR", cov_dir},
        {"CARGO_PROFILE_TEST_OPT_LEVEL", "1"},
        {"RUSTFLAGS", "-C instrument-coverage"},
        {"LLVM_PROFILE_FILE", Path.join(cov_dir, "refmd-%p-%m.profraw")}
      ]

      {_, status} =
        System.cmd(
          "cargo",
          [
            "test",
            "--workspace",
            "--exclude",
            "refmd-app",
            "--exclude",
            "refmd-perf-support",
            "--exclude",
            "refmd_nif",
            "--exclude",
            "refmd_renderer"
          ],
          env: env,
          into: IO.stream(:stdio, :line),
          stderr_to_stdout: true
        )

      if status != 0 do
        Mix.raise("Instrumented cargo test failed with exit status #{status}")
      end

      {_, git_status} =
        System.cmd(
          "cargo",
          ["test", "-p", "refmd-git", "--features", "ssh,tls-http"],
          env: env,
          into: IO.stream(:stdio, :line),
          stderr_to_stdout: true
        )

      if git_status != 0 do
        Mix.raise("Instrumented refmd-git transport tests failed with exit status #{git_status}")
      end

      profraws = Path.wildcard(Path.join(cov_dir, "*.profraw"))

      if profraws == [] do
        Mix.raise("No .profraw files produced in #{cov_dir}")
      end

      {out, merge_status} =
        System.cmd(profdata_bin, ["merge", "-sparse", "-o", profdata_path | profraws],
          stderr_to_stdout: true
        )

      if merge_status != 0 do
        Mix.raise("llvm-profdata merge failed:\n#{out}")
      end
    end

    test_bins = discover_instrumented_rust_binaries(Path.join(cov_dir, "debug"))

    if test_bins == [] do
      Mix.raise("No instrumented Rust test binaries found under #{cov_dir}/debug")
    end

    [first_bin | rest_bins] = test_bins
    object_args = [first_bin | Enum.flat_map(rest_bins, &["--object", &1])]

    Mix.shell().info("")
    Mix.shell().info("=== Rust Core Production Coverage (LLVM region/line report) ===")

    {report, cov_status} =
      System.cmd(
        cov_bin,
        [
          "report",
          "--instr-profile=#{profdata_path}",
          "--ignore-filename-regex=#{@rust_ignore_regex}"
          | object_args
        ],
        stderr_to_stdout: true
      )

    if cov_status != 0 do
      Mix.raise("llvm-cov report failed:\n#{report}")
    end

    Mix.shell().info(report)
  end

  defp discover_instrumented_rust_binaries(debug_dir) do
    candidates =
      Path.wildcard(Path.join(debug_dir, "deps/*")) ++
        Path.wildcard(Path.join(debug_dir, "build/*/*/out/*"))

    candidates
    |> Enum.uniq()
    |> Enum.filter(fn path ->
      base = Path.basename(path)

      File.regular?(path) and
        not String.contains?(base, ".") and
        not String.starts_with?(base, "build-script-") and
        match?({:ok, %{mode: mode}} when Bitwise.band(mode, 0o111) != 0, File.stat(path)) and
        has_llvm_cov_section?(path)
    end)
    |> Enum.sort()
  end

  defp has_llvm_cov_section?(path) do
    case File.read(path) do
      {:ok, bin} -> :binary.match(bin, "__llvm_prf_names") != :nomatch
      _ -> false
    end
  end

  defp ignored_module?(module_name, patterns) do
    mod_atom = String.to_atom("Elixir." <> module_name)

    Enum.any?(patterns, fn
      %Regex{} = re -> Regex.match?(re, module_name)
      atom when is_atom(atom) -> atom == mod_atom
      _ -> false
    end)
  end

  defp format_pct(val), do: :erlang.float_to_binary(val, decimals: 2)
end
