defmodule Refmd.RateLimitTest do
  use Refmd.DataCase, async: false

  alias Refmd.RateLimit

  setup do
    prev_rl = Application.get_env(:refmd, RateLimit)
    on_exit(fn -> Application.put_env(:refmd, RateLimit, prev_rl || []) end)
    :ok
  end

  test "ETS backend enforces limit-1, limit, and limit+1" do
    Application.put_env(:refmd, RateLimit, backend: :ets)
    assert RateLimit.backend() == :ets

    key = "ets-#{System.unique_integer([:positive])}"
    assert {:allow, 1} = RateLimit.hit(key, 60_000, 3)
    assert {:allow, 2} = RateLimit.hit(key, 60_000, 3)
    assert {:allow, 3} = RateLimit.hit(key, 60_000, 3)
    assert {:deny, retry_ms} = RateLimit.hit(key, 60_000, 3)
    assert retry_ms > 0
  end

  test "Postgres backend enforces exact window limit, resets on expiry, and prunes expired buckets" do
    Application.put_env(:refmd, RateLimit, backend: :postgres)
    assert RateLimit.backend() == :postgres

    key = "pg-#{System.unique_integer([:positive])}"
    scale = 60_000

    assert {:allow, 1} = RateLimit.hit(key, scale, 2)
    assert {:allow, 2} = RateLimit.hit(key, scale, 2)
    assert {:deny, retry_ms} = RateLimit.hit(key, scale, 2)
    assert retry_ms >= 1

    bucket_key = "#{key}:#{scale}"
    past = System.system_time(:millisecond) - 1

    Refmd.Repo.query!(
      "UPDATE rate_limit_buckets SET expires_at = $1 WHERE key = $2",
      [past, bucket_key]
    )

    assert {:allow, 1} = RateLimit.hit(key, scale, 2)

    stale_key = "stale-#{System.unique_integer([:positive])}"

    Refmd.Repo.query!(
      "INSERT INTO rate_limit_buckets (key, count, expires_at) VALUES ($1, 1, $2)",
      [stale_key, past]
    )

    assert :ok = RateLimit.prune_postgres()

    %{rows: rows} =
      Refmd.Repo.query!("SELECT key FROM rate_limit_buckets WHERE key = $1", [stale_key])

    assert rows == []
  end
end
