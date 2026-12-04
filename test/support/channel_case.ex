defmodule RefmdWeb.ChannelCase do
  @moduledoc """
  The test case for channels. Scope servers are shared processes, so the
  database sandbox is shared and tests run one at a time.
  """

  use ExUnit.CaseTemplate

  using do
    quote do
      import Phoenix.ChannelTest
      import RefmdWeb.ChannelCase

      @endpoint RefmdWeb.Endpoint
    end
  end

  setup tags do
    Refmd.DataCase.setup_sandbox(tags)
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})

    for {_, pid, _, _} <- DynamicSupervisor.which_children(Refmd.Sync.ScopeSupervisor) do
      DynamicSupervisor.terminate_child(Refmd.Sync.ScopeSupervisor, pid)
    end

    :ok
  end
end
