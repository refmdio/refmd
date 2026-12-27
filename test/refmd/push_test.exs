defmodule Refmd.PushTest do
  use Refmd.DataCase, async: false

  import Ecto.Query

  alias Refmd.{AccountsFixtures, Push, Repo}

  defp valid_sub(index) do
    %{
      "endpoint" => "https://push.example.com/sub/#{index}",
      "keys" => %{
        "p256dh" => String.duplicate("p", 32),
        "auth" => String.duplicate("a", 16)
      }
    }
  end

  test "enforces p256dh/auth key length bounds and rejects SSRF endpoints" do
    user = AccountsFixtures.user_fixture()

    # p256dh boundaries: 15 rejected, 16 allowed, 256 allowed, 257 rejected
    for {p_len, expected} <- [
          {15, {:error, :invalid_subscription}},
          {16, :ok},
          {256, :ok},
          {257, {:error, :invalid_subscription}}
        ] do
      res =
        Push.subscribe(user.id, %{
          "endpoint" => "https://push.example.com/p/#{p_len}",
          "keys" => %{
            "p256dh" => String.duplicate("p", p_len),
            "auth" => String.duplicate("a", 16)
          }
        })

      assert res == expected
    end

    # auth boundaries: 7 rejected, 8 allowed, 128 allowed, 129 rejected
    for {a_len, expected} <- [
          {7, {:error, :invalid_subscription}},
          {8, :ok},
          {128, :ok},
          {129, {:error, :invalid_subscription}}
        ] do
      res =
        Push.subscribe(user.id, %{
          "endpoint" => "https://push.example.com/a/#{a_len}",
          "keys" => %{
            "p256dh" => String.duplicate("p", 32),
            "auth" => String.duplicate("a", a_len)
          }
        })

      assert res == expected
    end

    # Private / cloud metadata / non-HTTPS endpoints rejected
    for bad_endpoint <- [
          "https://169.254.169.254/latest/meta-data",
          "https://127.0.0.1/push",
          "http://push.example.com/insecure"
        ] do
      assert {:error, :invalid_subscription} =
               Push.subscribe(user.id, %{
                 "endpoint" => bad_endpoint,
                 "keys" => %{
                   "p256dh" => String.duplicate("p", 32),
                   "auth" => String.duplicate("a", 16)
                 }
               })
    end
  end

  test "retains at most 16 subscriptions per user across 15, 16, and 17 registrations, evicting oldest" do
    user = AccountsFixtures.user_fixture()
    {:ok, user_bin} = Ecto.UUID.dump(user.id)

    for idx <- 1..15 do
      assert :ok = Push.subscribe(user.id, valid_sub(idx))
    end

    # Age subscription 1 so its updated_at is strictly oldest
    oldest_time = DateTime.add(DateTime.utc_now(), -3600, :second)

    from(s in "push_subscriptions",
      where: s.user_id == ^user_bin and s.endpoint == "https://push.example.com/sub/1"
    )
    |> Repo.update_all(set: [updated_at: oldest_time])

    assert length(Push.list(user.id)) == 15

    # 16th subscription fits at exact @max_per_user capacity without eviction
    assert :ok = Push.subscribe(user.id, valid_sub(16))
    listed_16 = Enum.map(Push.list(user.id), & &1.endpoint)
    assert length(listed_16) == 16
    assert "https://push.example.com/sub/1" in listed_16

    # 17th subscription evicts the oldest subscription (sub/1) while keeping total at 16
    assert :ok = Push.subscribe(user.id, valid_sub(17))
    listed_17 = Enum.map(Push.list(user.id), & &1.endpoint)
    assert length(listed_17) == 16
    refute "https://push.example.com/sub/1" in listed_17
    assert "https://push.example.com/sub/17" in listed_17
  end
end
