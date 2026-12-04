defmodule Refmd.RateLimit do
  @moduledoc """
  Counters for rate limits, kept in memory on each node. With several nodes,
  each limit applies per node.
  """

  use Hammer, backend: :ets
end
