defmodule Refmd.Cluster.Postgres do
  @moduledoc """
  PostgreSQL-backed peer discovery for Erlang clustering in environments
  without headless DNS records (such as container pools behind an ALB).

  Each node heartbeats its own `Node.self()` name into `cluster_nodes`,
  prunes stale entries, and connects to every other live peer via
  `Node.connect/1`.
  """

  use GenServer

  import Ecto.Query

  require Logger

  alias Refmd.Repo

  @default_interval_ms 5_000
  @default_ttl_ms 30_000

  def start_link(opts \\ []) do
    GenServer.start_link(__MODULE__, opts, name: Keyword.get(opts, :name, __MODULE__))
  end

  @impl true
  def init(opts) do
    Process.flag(:trap_exit, true)

    state = %{
      node_name: Keyword.get_lazy(opts, :node_name, fn -> Atom.to_string(Node.self()) end),
      interval_ms: Keyword.get(opts, :interval_ms, @default_interval_ms),
      ttl_ms: Keyword.get(opts, :ttl_ms, @default_ttl_ms),
      connect: Keyword.get(opts, :connect, &Node.connect/1),
      connected: Keyword.get(opts, :connected, &Node.list/0)
    }

    send(self(), :sync)
    {:ok, state}
  end

  @impl true
  def handle_info(:sync, state) do
    sync_once(state)
    Process.send_after(self(), :sync, state.interval_ms)
    {:noreply, state}
  end

  @impl true
  def terminate(_reason, %{node_name: node_name}) do
    if node_name != "nonode@nohost" do
      try do
        from(n in "cluster_nodes", where: n.name == ^node_name)
        |> Repo.delete_all()
      rescue
        _ -> :ok
      end
    end

    :ok
  end

  @doc false
  def sync_once(state) do
    if state.node_name == "nonode@nohost" do
      :ok
    else
      now = System.system_time(:millisecond)
      cutoff = now - state.ttl_ms

      try do
        Repo.insert_all(
          "cluster_nodes",
          [%{name: state.node_name, seen_at: now}],
          on_conflict: [set: [seen_at: now]],
          conflict_target: :name
        )

        from(n in "cluster_nodes", where: n.seen_at < ^cutoff)
        |> Repo.delete_all()

        peers =
          from(n in "cluster_nodes",
            where: n.name != ^state.node_name and n.seen_at >= ^cutoff,
            select: n.name
          )
          |> Repo.all()

        already = MapSet.new(state.connected.(), &Atom.to_string/1)

        for peer <- peers, not MapSet.member?(already, peer) do
          peer_atom = String.to_atom(peer)

          case state.connect.(peer_atom) do
            true -> Logger.info("Cluster connected to #{peer}")
            _ -> :ok
          end
        end
      rescue
        error ->
          Logger.warning("Cluster peer sync failed: #{Exception.message(error)}")
      end

      :ok
    end
  end
end
