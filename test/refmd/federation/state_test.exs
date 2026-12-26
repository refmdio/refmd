defmodule Refmd.Federation.StateTest do
  use Refmd.DataCase, async: false

  alias Refmd.Federation.State

  setup do
    State.clear_all()
    State.clear_s2s_nonces()
    on_exit(fn -> State.clear_all() end)
    :ok
  end

  test "enforces presence nonce replay protection and allows reuse after expiry" do
    now = 1_700_000_000_000
    nonce = :crypto.strong_rand_bytes(16)

    refute State.presence_nonce_replayed?("beta.test", nonce, now)
    assert :ok = State.record_presence_nonce("beta.test", nonce, now + 60_000, now)
    assert State.presence_nonce_replayed?("beta.test", nonce, now + 1_000)

    assert {:error, :replayed} =
             State.record_presence_nonce("beta.test", nonce, now + 60_000, now + 1_000)

    # Expired nonce can be reused
    refute State.presence_nonce_replayed?("beta.test", nonce, now + 60_001)
    assert :ok = State.record_presence_nonce("beta.test", nonce, now + 120_000, now + 60_001)
  end

  test "enforces persistent S2S nonce replay protection and allows reuse after expiry" do
    now = 1_700_000_000_000
    nonce = :crypto.strong_rand_bytes(16)

    refute State.s2s_nonce_replayed?("beta.test", nonce, now)
    assert :ok = State.record_s2s_nonce("beta.test", nonce, now + 60_000, now)
    assert State.s2s_nonce_replayed?("beta.test", nonce, now + 1_000)

    assert {:error, :replayed} =
             State.record_s2s_nonce("beta.test", nonce, now + 60_000, now + 1_000)

    refute State.s2s_nonce_replayed?("beta.test", nonce, now + 60_001)
    assert :ok = State.record_s2s_nonce("beta.test", nonce, now + 120_000, now + 60_001)
  end

  test "caches workspace peers with generation guard, invalidates locally and via PubSub, and prunes cooldowns" do
    ws = :crypto.strong_rand_bytes(16)
    now = 1_700_000_000_000

    assert :miss = State.get_cached_peers(ws, now)
    gen0 = State.peer_cache_gen(ws)

    assert :ok = State.put_cached_peers(ws, ["beta.test"], 30_000, now, gen0)
    assert {:ok, ["beta.test"]} = State.get_cached_peers(ws, now + 1_000)
    assert :miss = State.get_cached_peers(ws, now + 31_000)

    assert :ok = State.invalidate_cached_peers(ws)
    assert :miss = State.get_cached_peers(ws, now + 1_000)

    # Stale generation is ignored (prevents TOCTOU resurrection)
    assert :ok = State.put_cached_peers(ws, ["stale.test"], 30_000, now, gen0)
    assert :miss = State.get_cached_peers(ws, now + 1_000)

    # PubSub invalidation message & unknown info messages are handled cleanly
    send(Process.whereis(State), {:invalidate_peers, ws})
    send(Process.whereis(State), :unexpected_info)
    assert Process.alive?(Process.whereis(State))

    # Cooldown insertion works and prunes when reaching 4096 entries
    for i <- 1..4_096 do
      :ets.insert(:refmd_federation_cooldowns, {{:test, i}, now - 1})
    end

    assert :ok = State.put_cooldown({:test, :fresh}, now + 10_000, now)
    assert :ets.info(:refmd_federation_cooldowns, :size) == 1
  end
end
