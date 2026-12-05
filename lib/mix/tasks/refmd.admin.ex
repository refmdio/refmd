defmodule Mix.Tasks.Refmd.Admin do
  @shortdoc "Administers the deployment (users, usage, retention)"

  @moduledoc """
  Runs an administration command of `Refmd.Admin`, as `bin/refmd eval 'Refmd.Release.admin()'` does in a
  release:

      mix refmd.admin users
      mix refmd.admin disable user@example.com
  """

  use Mix.Task

  @requirements ["app.start"]

  @impl true
  def run(args) do
    case Refmd.Admin.run(args) do
      0 -> :ok
      status -> exit({:shutdown, status})
    end
  end
end
