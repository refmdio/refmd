# Creates users without accounts and prints one socket token per line, for
# the live WebSocket sync benchmarks (crates/engine/tests/live_sync_perf.rs):
#
#   mix do run --no-start test/perf/refmd/scripts/env.exs + run test/perf/refmd/scripts/tokens.exs 6 > tokens.txt

count = System.argv() |> List.first("10") |> String.to_integer()
run = System.unique_integer([:positive])

for index <- 1..count do
  email = "perf-#{run}-#{index}@example.com"
  {:ok, user} = Refmd.Accounts.register_without_password(email)
  IO.puts(RefmdWeb.SocketToken.issue(user))
end
