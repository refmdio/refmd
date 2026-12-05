defmodule Refmd.Clock do
  @moduledoc """
  The server's clock for decisions that tests need to make at a fixed time,
  such as the window of signed requests and the expiry of share links. Tests
  set `config :refmd, :clock, milliseconds`; otherwise it is the system clock.
  """

  @doc "The current time in milliseconds since the Unix epoch."
  @spec now_ms() :: integer()
  def now_ms do
    case Application.get_env(:refmd, :clock) do
      nil -> System.system_time(:millisecond)
      fixed -> fixed
    end
  end
end
