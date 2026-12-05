defmodule Refmd.Clock do
  @moduledoc """
  The server's clock for decisions that tests need to make at a fixed time,
  such as the window of signed requests and the expiry of share links. Only
  builds compiled with `config :refmd, :clock_overridable, true` (the test
  configuration) read a fixed time from `config :refmd, :clock`; every other
  build uses the system clock, whatever its configuration says.
  """

  @overridable Application.compile_env(:refmd, :clock_overridable, false)

  @doc "The current time in milliseconds since the Unix epoch."
  @spec now_ms() :: integer()
  if @overridable do
    def now_ms do
      case Application.get_env(:refmd, :clock) do
        nil -> System.system_time(:millisecond)
        fixed -> fixed
      end
    end
  else
    def now_ms, do: System.system_time(:millisecond)
  end
end
