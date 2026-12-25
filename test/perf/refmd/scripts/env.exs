# Configuration for performance measurements, strictly isolated from
# development and production databases/storage/assets.
#
# Run before other tasks in the same VM without starting the application:
#   MIX_ENV=test PORT=<port> mix do run --no-start test/perf/refmd/scripts/env.exs + ...

if Code.ensure_loaded?(Mix) and Mix.env() == :prod do
  raise "Refusing to load test/perf/refmd/scripts/env.exs in MIX_ENV=prod"
end

repo = Application.get_env(:refmd, Refmd.Repo) || []

Application.put_env(
  :refmd,
  Refmd.Repo,
  Keyword.merge(repo,
    database: "refmd_perf",
    pool: DBConnection.ConnectionPool,
    pool_size: 20
  )
)

port = String.to_integer(System.get_env("PORT", "4157"))
endpoint = Application.get_env(:refmd, RefmdWeb.Endpoint) || []

endpoint_overrides = [
  watchers: [],
  code_reloader: false,
  debug_errors: false,
  check_origin: false,
  url: [host: "127.0.0.1", port: port],
  http: [ip: {127, 0, 0, 1}, port: port],
  server: System.get_env("PHX_SERVER") == "true"
]

Application.put_env(
  :refmd,
  RefmdWeb.Endpoint,
  Keyword.merge(endpoint, endpoint_overrides)
)

Application.put_env(
  :refmd,
  Refmd.Storage,
  adapter: Refmd.Storage.Local,
  root: Path.join(System.tmp_dir!(), "refmd-perf-storage")
)

if public_dir = System.get_env("REFMD_PERF_WEB_PUBLIC_DIR") do
  rekindle = Application.get_env(:refmd, Rekindle, [])
  rekindle = Keyword.put(rekindle, :public_dir, Path.expand(public_dir))

  rekindle =
    if System.get_env("REFMD_PERF_WEB_HARNESS") == "1" do
      targets = Keyword.get(rekindle, :targets, [])
      web = Keyword.get(targets, :web, [])
      web = Keyword.put(web, :features, ["perf-harness-web"])
      Keyword.put(rekindle, :targets, Keyword.put(targets, :web, web))
    else
      rekindle
    end

  Application.put_env(:refmd, Rekindle, rekindle)
end

# Optional artificial HTTP API delay strictly for causal verification (Red proof)
# confirming client Settle timers wait for real async HTTP responses rather than
# stopping on frame 1. Zero impact when unset (normal benchmark runs).
case Integer.parse(System.get_env("REFMD_PERF_INJECT_DELAY_MS", "0")) do
  {delay_ms, ""} when delay_ms > 0 ->
    {:ok, _} = Application.ensure_all_started(:telemetry)

    unless Code.ensure_loaded?(Refmd.Perf.InjectDelayHook) do
      defmodule Refmd.Perf.InjectDelayHook do
        @moduledoc false
        def handle(_event, _measurements, %{conn: conn}, ms) do
          if String.starts_with?(conn.request_path, "/api/account/") or
               String.starts_with?(conn.request_path, "/api/invitations") or
               String.starts_with?(conn.request_path, "/api/workspaces/") do
            Process.sleep(ms)
          end
        end
      end
    end

    handler_id = "refmd-perf-inject-api-delay"
    :telemetry.detach(handler_id)

    :telemetry.attach(
      handler_id,
      [:phoenix, :router_dispatch, :start],
      &Refmd.Perf.InjectDelayHook.handle/4,
      delay_ms
    )

  _ ->
    :ok
end

Logger.configure(level: :warning)
