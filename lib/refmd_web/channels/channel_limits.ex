defmodule RefmdWeb.ChannelLimits do
  @moduledoc """
  Limits the channels one connection holds: at most 256 in all, and at most 4
  joined to workspaces or accounts that do not exist yet, which a client joins
  only to create them.
  """

  @registry __MODULE__
  @max_channels 256
  @max_creating 4

  def child_spec(_opts), do: Registry.child_spec(keys: :duplicate, name: @registry)

  @doc """
  Admits the calling channel process for the connection of `socket`;
  `kind` is `:creating` for a join that may create its scope.
  """
  @spec admit(Phoenix.Socket.t(), :joined | :creating) :: :ok | {:error, :limit}
  def admit(%Phoenix.Socket{transport_pid: transport}, kind) when is_pid(transport) do
    held = Registry.lookup(@registry, transport)
    creating = Enum.count(held, fn {_pid, value} -> value == :creating end)

    cond do
      length(held) >= @max_channels -> {:error, :limit}
      kind == :creating and creating >= @max_creating -> {:error, :limit}
      true -> with {:ok, _} <- Registry.register(@registry, transport, kind), do: :ok
    end
  end

  # Channel tests may run without a transport process.
  def admit(_socket, _kind), do: :ok
end
