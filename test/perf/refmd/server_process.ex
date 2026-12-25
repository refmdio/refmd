defmodule Refmd.Perf.ServerProcess do
  @moduledoc false
  # Lifecycle management for the isolated ephemeral Phoenix + PostgreSQL perf
  # server, isolated Desktop/Web perf-harness builds, and official Desktop
  # plugin directory preparation (`tmp/perf/plugins-desktop`).

  @results_dir "tmp/perf"
  @perf_target_dir "target/perf-harness"
  @perf_web_public_dir "tmp/perf/public"
  @desktop_plugins_dir "tmp/perf/plugins-desktop"
  @env_script "test/perf/refmd/scripts/env.exs"

  def perf_target_dir, do: @perf_target_dir
  def perf_web_public_dir, do: @perf_web_public_dir
  def desktop_plugins_dir, do: @desktop_plugins_dir
  def env_script, do: @env_script

  @spec allocate_ephemeral_port!() :: pos_integer()
  def allocate_ephemeral_port! do
    {:ok, sock} = :gen_tcp.listen(0, [:binary, ip: {127, 0, 0, 1}, reuseaddr: true])
    {:ok, port} = :inet.port(sock)
    :gen_tcp.close(sock)
    port
  end

  @spec prepare_desktop_plugins!() :: String.t()
  def prepare_desktop_plugins! do
    manifest_path = Path.expand("priv/static/plugins/web/manifest.json")

    unless File.exists?(manifest_path) do
      Mix.raise(
        "Official plugin manifest missing at #{manifest_path}. Build official plugins first."
      )
    end

    out_dir = Path.expand(@desktop_plugins_dir)
    File.rm_rf!(out_dir)
    File.mkdir_p!(out_dir)
    src_dir = Path.dirname(manifest_path)

    plugins =
      manifest_path
      |> File.read!()
      |> JSON.decode!()
      |> Map.get("plugins", [])

    Enum.each(plugins, fn plugin ->
      id = plugin["id"]
      file = plugin["file"]

      case String.split(id, ".") do
        ["org", "refmd", short] when is_binary(file) ->
          src = Path.join(src_dir, file)
          dst = Path.join(out_dir, "refmd_plugin_#{short}.wasm")

          if File.exists?(src) do
            File.cp!(src, dst)
          end

        _ ->
          :ok
      end
    end)

    out_dir
  end

  @spec build_isolated_desktop!(list({String.t(), String.t()}), boolean()) :: String.t()
  def build_isolated_desktop!(env, verbose) do
    cmd!(
      "cargo",
      [
        "build",
        "-p",
        "app",
        "--target-dir",
        @perf_target_dir,
        "--features",
        "perf-harness-desktop",
        "--release",
        "--bin",
        "desktop"
      ],
      env,
      verbose
    )

    Path.expand(Path.join(@perf_target_dir, "release/desktop"))
  end

  @spec build_isolated_web!(boolean()) :: String.t()
  def build_isolated_web!(verbose) do
    public_dir = Path.expand(@perf_web_public_dir)
    rekindle_dir = Path.join(public_dir, "rekindle")
    plugins_dir = Path.expand("priv/static/plugins/web")

    if System.get_env("REFMD_PERF_REUSE_WEB_BUNDLE") == "1" and
         File.dir?(Path.join(rekindle_dir, "web")) do
      Mix.Tasks.Refmd.OptimizeWeb.compress_directory!(rekindle_dir)
      Mix.Tasks.Refmd.OptimizeWeb.compress_directory!(plugins_dir)
      public_dir
    else
      File.rm_rf!(Path.join(rekindle_dir, "web"))
      File.mkdir_p!(public_dir)

      fonts_dir = Path.expand("priv/static/fonts/web")

      unless File.exists?(Path.join(plugins_dir, "manifest.json")) do
        Mix.raise("REFMD_WEB_PLUGINS manifest missing in #{plugins_dir}")
      end

      build_env =
        [
          {"MIX_ENV", "test"},
          {"CARGO_TARGET_DIR", Path.expand(@perf_target_dir)},
          {"REFMD_PERF_WEB_PUBLIC_DIR", public_dir},
          {"REFMD_PERF_WEB_HARNESS", "1"},
          {"REFMD_WEB_PLUGINS", plugins_dir}
        ] ++ Mix.Tasks.Refmd.OptimizeWeb.build_env()

      build_env =
        if File.exists?(Path.join(fonts_dir, "manifest.json")),
          do: [{"REFMD_WEB_FONTS", fonts_dir} | build_env],
          else: build_env

      cmd!(
        "mix",
        [
          "do",
          "run",
          "--no-start",
          @env_script,
          "+",
          "rekindle.build",
          "web",
          "--release"
        ],
        build_env,
        verbose
      )

      Mix.Tasks.Refmd.OptimizeWeb.optimize_wasm_directory!(rekindle_dir)
      Mix.Tasks.Refmd.OptimizeWeb.compress_directory!(rekindle_dir)
      Mix.Tasks.Refmd.OptimizeWeb.compress_directory!(plugins_dir)
      public_dir
    end
  end

  @spec truncate_perf_db!() :: :ok
  def truncate_perf_db! do
    {:ok, %{rows: rows}} =
      Refmd.Repo.query(
        "SELECT tablename FROM pg_tables WHERE schemaname = 'public' AND tablename <> 'schema_migrations'"
      )

    tables = Enum.map(rows, fn [t] -> ~s("#{t}") end)

    if tables != [] do
      {:ok, _} =
        Refmd.Repo.query("TRUNCATE TABLE #{Enum.join(tables, ", ")} RESTART IDENTITY CASCADE")
    end

    :ok
  end

  @spec start!(pos_integer(), boolean(), keyword()) :: {port(), integer() | nil, String.t()}
  def start!(port, verbose, opts \\ []) do
    public_dir = Keyword.get(opts, :public_dir, Path.expand(@perf_web_public_dir))

    inject_delay_ms =
      Keyword.get(opts, :inject_delay_ms, System.get_env("REFMD_PERF_INJECT_DELAY_MS"))

    File.mkdir_p!(@results_dir)
    File.rm_rf!(Path.join(System.tmp_dir!(), "refmd-perf-storage"))
    Mix.Tasks.Refmd.OptimizeWeb.compress_directory!(Path.expand("priv/static/plugins/web"))

    cmd!(
      "mix",
      [
        "do",
        "run",
        "--no-start",
        @env_script,
        "+",
        "ecto.create",
        "--quiet",
        "+",
        "ecto.migrate",
        "--quiet",
        "+",
        "run",
        "-e",
        "Refmd.Perf.ServerProcess.truncate_perf_db!()"
      ],
      [{"MIX_ENV", "test"}, {"PORT", Integer.to_string(port)}],
      verbose
    )

    mix_exe = System.find_executable("mix") || Mix.raise("mix executable not found")
    log_path = Path.expand(Path.join(@results_dir, ".perf-server-#{port}.log"))
    File.write!(log_path, "")

    server_env = [
      {~c"MIX_ENV", ~c"test"},
      {~c"PORT", String.to_charlist(Integer.to_string(port))},
      {~c"PHX_SERVER", ~c"true"},
      {~c"REFMD_PERF_WEB_PUBLIC_DIR", String.to_charlist(public_dir)}
    ]

    server_env =
      if is_binary(inject_delay_ms) and inject_delay_ms != "" do
        [{~c"REFMD_PERF_INJECT_DELAY_MS", String.to_charlist(inject_delay_ms)} | server_env]
      else
        server_env
      end

    port_ref =
      Port.open({:spawn_executable, "/bin/sh"}, [
        :binary,
        :exit_status,
        args: [
          "-c",
          ~s(exec "$1" do run --no-start "$2" + phx.server > "$3" 2>&1),
          "perf-server",
          mix_exe,
          @env_script,
          log_path
        ],
        env: server_env
      ])

    os_pid =
      case Port.info(port_ref, :os_pid) do
        {:os_pid, pid} -> pid
        _ -> nil
      end

    wait_until_http_ready!(port_ref, port, 45_000, log_path)
    {port_ref, os_pid, log_path}
  end

  @spec stop({port(), integer() | nil, String.t()}) :: :ok
  def stop({port_ref, os_pid, log_path}) do
    if is_integer(os_pid) do
      pid_s = Integer.to_string(os_pid)
      System.cmd("pkill", ["-TERM", "-P", pid_s], stderr_to_stdout: true)
      System.cmd("kill", ["-TERM", pid_s], stderr_to_stdout: true)

      receive do
        {^port_ref, {:exit_status, _}} -> :ok
      after
        2_000 ->
          System.cmd("pkill", ["-KILL", "-P", pid_s], stderr_to_stdout: true)
          System.cmd("kill", ["-KILL", pid_s], stderr_to_stdout: true)
      end
    end

    try do
      Port.close(port_ref)
    rescue
      _ -> :ok
    end

    if File.exists?(log_path) do
      log = File.read!(log_path)

      if String.contains?(log, "Could not check origin") or String.contains?(log, "[error]") do
        Mix.shell().error("WARN: perf Phoenix server logged errors:\n#{read_log_tail(log_path)}")
      end
    end

    :ok
  end

  @spec cmd!(String.t(), [String.t()], list({String.t(), String.t()}), boolean()) :: :ok
  def cmd!(program, args, env, verbose) do
    opts =
      if verbose do
        [env: env, into: IO.stream(:stdio, :line), stderr_to_stdout: true]
      else
        [env: env, stderr_to_stdout: true]
      end

    {output, status} = System.cmd(program, args, opts)

    if status != 0 do
      unless verbose do
        IO.puts(output)
      end

      Mix.raise("Command failed (#{status}): #{program} #{Enum.join(args, " ")}")
    end

    unless verbose do
      output
      |> String.split("\n")
      |> Enum.filter(fn line ->
        String.contains?(line, "[perf]") or String.contains?(line, "p50=") or
          String.contains?(line, "WARN")
      end)
      |> Enum.each(&Mix.shell().info("  " <> String.trim(&1)))
    end

    :ok
  end

  defp wait_until_http_ready!(port_ref, port, timeout_ms, log_path) do
    deadline = System.monotonic_time(:millisecond) + timeout_ms
    do_wait_http(port_ref, port, deadline, log_path)
  end

  defp do_wait_http(port_ref, port, deadline, log_path) do
    receive do
      {^port_ref, {:exit_status, code}} ->
        Mix.raise(
          "Perf Phoenix server exited early (status=#{code}).\nLog:\n#{read_log_tail(log_path)}"
        )
    after
      0 -> :ok
    end

    if System.monotonic_time(:millisecond) > deadline do
      Mix.raise(
        "Timed out waiting for perf Phoenix server on 127.0.0.1:#{port}.\nLog:\n#{read_log_tail(log_path)}"
      )
    end

    case probe_http_login(port) do
      :ok ->
        :ok

      :retry ->
        Process.sleep(150)
        do_wait_http(port_ref, port, deadline, log_path)
    end
  end

  defp probe_http_login(port) do
    case :gen_tcp.connect(~c"127.0.0.1", port, [:binary, active: false], 250) do
      {:ok, sock} ->
        :ok =
          :gen_tcp.send(
            sock,
            "GET /login HTTP/1.1\r\nHost: 127.0.0.1:#{port}\r\nConnection: close\r\n\r\n"
          )

        res =
          case :gen_tcp.recv(sock, 0, 500) do
            {:ok, "HTTP/1.1 200" <> _} -> :ok
            {:ok, "HTTP/1.0 200" <> _} -> :ok
            _ -> :retry
          end

        :gen_tcp.close(sock)
        res

      {:error, _} ->
        :retry
    end
  end

  defp read_log_tail(path) do
    if File.exists?(path), do: File.read!(path) |> String.slice(-2000, 2000), else: "(no log)"
  end
end
