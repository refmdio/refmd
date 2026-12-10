defmodule Refmd.ClusterPostgresTest do
  use Refmd.DataCase, async: false

  import Ecto.Query

  alias Refmd.Cluster.Postgres
  alias Refmd.Repo

  test "registers own node, prunes stale peers, and connects to live peers" do
    now = System.system_time(:millisecond)

    Repo.insert_all("cluster_nodes", [
      %{name: "refmd@10.62.1.22", seen_at: now},
      %{name: "refmd@10.62.1.99", seen_at: now - 60_000}
    ])

    parent = self()

    state = %{
      node_name: "refmd@10.62.1.23",
      ttl_ms: 30_000,
      connect: fn peer ->
        send(parent, {:connect, peer})
        true
      end,
      connected: fn -> [] end
    }

    assert :ok = Postgres.sync_once(state)
    assert_received {:connect, :"refmd@10.62.1.22"}
    refute_received {:connect, :"refmd@10.62.1.99"}

    names =
      from(n in "cluster_nodes", select: n.name, order_by: n.name)
      |> Repo.all()

    assert names == ["refmd@10.62.1.22", "refmd@10.62.1.23"]
  end

  test "skips already connected peers" do
    now = System.system_time(:millisecond)
    Repo.insert_all("cluster_nodes", [%{name: "refmd@10.62.1.22", seen_at: now}])

    parent = self()

    state = %{
      node_name: "refmd@10.62.1.23",
      ttl_ms: 30_000,
      connect: fn peer ->
        send(parent, {:connect, peer})
        true
      end,
      connected: fn -> [:"refmd@10.62.1.22"] end
    }

    assert :ok = Postgres.sync_once(state)
    refute_received {:connect, _}
  end
end
