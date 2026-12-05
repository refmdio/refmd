# Channel tests wait for pushes from other processes; a loaded machine can
# take longer than ExUnit's default of 100 ms to deliver them.
ExUnit.start(assert_receive_timeout: 1_000)
Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, :manual)
