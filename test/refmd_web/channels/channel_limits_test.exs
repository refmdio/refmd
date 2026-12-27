defmodule RefmdWeb.ChannelLimitsTest do
  use ExUnit.Case, async: true

  alias RefmdWeb.ChannelLimits

  defp spawn_channel_holder(socket, kind) do
    parent = self()

    pid =
      spawn(fn ->
        res = ChannelLimits.admit(socket, kind)
        send(parent, {:admitted, self(), res})

        receive do
          :stop -> :ok
        end
      end)

    assert_receive {:admitted, ^pid, res}, 1_000
    {pid, res}
  end

  defp wait_until_count(transport, expected) do
    Enum.find_value(1..100, false, fn _ ->
      if length(Registry.lookup(ChannelLimits, transport)) == expected do
        true
      else
        Process.sleep(2)
        nil
      end
    end)
    |> assert()
  end

  test "admits without a transport pid for headless channel tests" do
    assert :ok = ChannelLimits.admit(%Phoenix.Socket{transport_pid: nil}, :creating)
  end

  test "enforces @max_creating = 4 across 3, 4, and 5 creating joins while still admitting :joined" do
    transport = spawn(fn -> Process.sleep(:infinity) end)
    on_exit(fn -> Process.exit(transport, :kill) end)
    socket = %Phoenix.Socket{transport_pid: transport}

    holders =
      for _ <- 1..4 do
        {pid, :ok} = spawn_channel_holder(socket, :creating)
        pid
      end

    on_exit(fn -> Enum.each(holders, &Process.exit(&1, :kill)) end)

    # 5th :creating join is rejected at @max_creating = 4
    {extra_creating, res5} = spawn_channel_holder(socket, :creating)
    assert res5 == {:error, :limit}
    send(extra_creating, :stop)

    # Regular :joined channel is still admitted because total channels (4) < 256
    {joined_pid, joined_res} = spawn_channel_holder(socket, :joined)
    assert joined_res == :ok
    ref_j = Process.monitor(joined_pid)
    send(joined_pid, :stop)
    assert_receive {:DOWN, ^ref_j, :process, ^joined_pid, :normal}
    wait_until_count(transport, 4)

    # Exiting one :creating holder immediately frees a :creating slot
    [first | _] = holders
    ref = Process.monitor(first)
    send(first, :stop)
    assert_receive {:DOWN, ^ref, :process, ^first, :normal}
    wait_until_count(transport, 3)

    {replacement, rep_res} = spawn_channel_holder(socket, :creating)
    assert rep_res == :ok
    send(replacement, :stop)
  end

  test "enforces @max_channels = 256 across 255, 256, and 257 channels and releases on process exit" do
    transport = spawn(fn -> Process.sleep(:infinity) end)
    on_exit(fn -> Process.exit(transport, :kill) end)
    socket = %Phoenix.Socket{transport_pid: transport}

    holders =
      for _ <- 1..255 do
        {pid, :ok} = spawn_channel_holder(socket, :joined)
        pid
      end

    # 256th channel succeeds at exact @max_channels limit
    {pid256, res256} = spawn_channel_holder(socket, :joined)
    assert res256 == :ok

    on_exit(fn -> Enum.each([pid256 | holders], &Process.exit(&1, :kill)) end)

    # 257th channel is rejected with {:error, :limit}
    {pid257, res257} = spawn_channel_holder(socket, :joined)
    assert res257 == {:error, :limit}
    send(pid257, :stop)

    # Exiting pid256 frees capacity so the next channel is admitted
    ref = Process.monitor(pid256)
    send(pid256, :stop)
    assert_receive {:DOWN, ^ref, :process, ^pid256, :normal}
    wait_until_count(transport, 255)

    {pid_next, res_next} = spawn_channel_holder(socket, :joined)
    assert res_next == :ok
    send(pid_next, :stop)
  end
end
