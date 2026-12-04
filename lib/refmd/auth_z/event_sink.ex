defmodule Refmd.AuthZ.EventSink do
  @moduledoc "Logs authorization server events without token material."

  @behaviour AttestoPhoenix.EventSink

  require Logger

  @impl true
  def on_event(event) do
    Logger.debug(fn -> "OAuth event #{inspect(Map.get(event, :type))}" end)
  end
end
