defmodule RefmdWeb.Plugs.RateLimitTest do
  use RefmdWeb.ConnCase, async: false

  test "login code requests are limited per email address" do
    email = "limit#{System.unique_integer([:positive])}@example.com"

    statuses =
      for _ <- 1..6 do
        build_conn()
        |> Map.put(:remote_ip, {10, 0, 0, :rand.uniform(250)})
        |> post("/login/code/request", %{"email" => email})
        |> Map.fetch!(:status)
      end

    assert Enum.take(statuses, 5) |> Enum.all?(&(&1 != 429))
    assert List.last(statuses) == 429
  end

  test "guest registration is limited per address" do
    address = {10, 1, 0, :rand.uniform(250)}

    statuses =
      for _ <- 1..21 do
        build_conn()
        |> Map.put(:remote_ip, address)
        |> post("/api/guests", %{})
        |> Map.fetch!(:status)
      end

    assert Enum.count(statuses, &(&1 == 429)) == 1
  end
end
