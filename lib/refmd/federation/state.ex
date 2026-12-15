defmodule Refmd.Federation.State do
  @moduledoc """
  Supervised owner of all federation ETS tables (`:refmd_federation_keys`,
  `:refmd_federation_well_known`, `:refmd_federation_circuits`,
  `:refmd_federation_semaphore`, `:refmd_federation_cooldowns`).

  Owning these tables inside a permanent GenServer started before `Oban` and
  `RefmdWeb.Endpoint` guarantees that transient HTTP handler or task exits can
  never destroy caches, semaphores, or circuit breakers.
  """

  use GenServer

  @tables [
    :refmd_federation_keys,
    :refmd_federation_well_known,
    :refmd_federation_circuits,
    :refmd_federation_semaphore,
    :refmd_federation_cooldowns
  ]

  def start_link(opts \\ []) do
    GenServer.start_link(__MODULE__, opts, name: __MODULE__)
  end

  @impl true
  def init(_opts) do
    for table <- @tables do
      if :ets.whereis(table) == :undefined do
        :ets.new(table, [
          :named_table,
          :public,
          :set,
          read_concurrency: true,
          write_concurrency: true
        ])
      end
    end

    {:ok, %{}}
  end

  @doc "Clears all federation ETS tables (for tests)."
  def clear_all do
    for table <- @tables do
      if :ets.whereis(table) != :undefined do
        :ets.delete_all_objects(table)
      end
    end

    :ok
  end
end
