# Creates users without accounts and prints one socket token per line, for
# the engine's performance measurements (crates/engine/tests/perf.rs):
#
#     mix do run --no-start test/perf/env.exs + run test/perf/tokens.exs 60 > tokens.txt

count = System.argv() |> List.first("10") |> String.to_integer()
run = System.unique_integer([:positive])

for index <- 1..count do
  email = "perf-#{run}-#{index}@example.com"
  {:ok, user} = Refmd.Accounts.register_without_password(email, authorize?: false)
  IO.puts(RefmdWeb.SocketToken.issue(user))
end
