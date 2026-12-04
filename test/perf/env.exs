# Configuration for performance measurements against a development server,
# kept apart from the development database. Run before other tasks in the same
# VM, without starting the application:
#
#     PORT=4157 elixir --sname refmd_perf -S mix do \
#       run --no-start test/perf/env.exs + ecto.create + ecto.migrate + phx.server
#
# The database is `refmd_perf`; logging, code reloading, and asset watchers are
# turned off so that they do not distort the measurements.

repo = Application.get_env(:refmd, Refmd.Repo)

Application.put_env(
  :refmd,
  Refmd.Repo,
  Keyword.merge(repo, database: "refmd_perf", pool_size: 20)
)

endpoint = Application.get_env(:refmd, RefmdWeb.Endpoint)

Application.put_env(
  :refmd,
  RefmdWeb.Endpoint,
  Keyword.merge(endpoint, watchers: [], code_reloader: false, debug_errors: false)
)

Logger.configure(level: :warning)
