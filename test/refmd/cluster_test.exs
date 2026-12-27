defmodule Refmd.ClusterTest do
  use ExUnit.Case, async: false

  alias Refmd.Cluster

  setup do
    prev_strat = Application.get_env(:refmd, :cluster_strategy)
    prev_dns = Application.get_env(:refmd, :dns_cluster_query)

    on_exit(fn ->
      if is_nil(prev_strat),
        do: Application.delete_env(:refmd, :cluster_strategy),
        else: Application.put_env(:refmd, :cluster_strategy, prev_strat)

      if is_nil(prev_dns),
        do: Application.delete_env(:refmd, :dns_cluster_query),
        else: Application.put_env(:refmd, :dns_cluster_query, prev_dns)
    end)

    :ok
  end

  test "reports clustering modes from application config" do
    Application.delete_env(:refmd, :cluster_strategy)
    Application.delete_env(:refmd, :dns_cluster_query)
    assert Cluster.mode() == :disabled
    assert Cluster.start() == :ok

    Application.put_env(:refmd, :dns_cluster_query, "refmd.internal")
    assert Cluster.mode() == {:dns, "refmd.internal"}

    Application.put_env(:refmd, :dns_cluster_query, "postgres")
    assert Cluster.mode() == :postgres

    Application.put_env(:refmd, :cluster_strategy, :postgres)
    Application.delete_env(:refmd, :dns_cluster_query)
    assert Cluster.mode() == :postgres

    prev_cookie = System.get_env("RELEASE_COOKIE")

    on_exit(fn ->
      if prev_cookie,
        do: System.put_env("RELEASE_COOKIE", prev_cookie),
        else: System.delete_env("RELEASE_COOKIE")
    end)

    if not Node.alive?() do
      System.delete_env("RELEASE_COOKIE")

      assert_raise RuntimeError, ~r/RELEASE_COOKIE must be set/, fn ->
        Cluster.start()
      end
    end
  end
end
