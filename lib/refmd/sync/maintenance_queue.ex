defmodule Refmd.Sync.MaintenanceQueue do
  @moduledoc """
  Leaf Oban enqueue helpers for background workspace maintenance jobs executed
  by `Refmd.Sync.Retention`.
  """

  @worker "Refmd.Sync.Retention"

  @doc "Schedules asynchronous cleanup of a deleted workspace's storage and dependents."
  @spec schedule_deleted_workspace_cleanup(binary(), non_neg_integer()) :: :ok
  def schedule_deleted_workspace_cleanup(workspace, schedule_in \\ 0)
      when is_binary(workspace) and is_integer(schedule_in) and schedule_in >= 0 do
    %{
      "action" => "cleanup_deleted_workspace",
      "workspace" => Base.url_encode64(workspace, padding: false)
    }
    |> Oban.Job.new(
      worker: @worker,
      queue: :maintenance,
      max_attempts: 3,
      schedule_in: schedule_in
    )
    |> Oban.insert()

    :ok
  end

  @doc "Schedules asynchronous local purge and 30-day removal proof persistence after the last local member leaves."
  @spec schedule_last_local_member_left(binary()) :: :ok
  def schedule_last_local_member_left(workspace) when is_binary(workspace) do
    %{
      "action" => "last_local_member_left",
      "workspace" => Base.url_encode64(workspace, padding: false)
    }
    |> Oban.Job.new(worker: @worker, queue: :maintenance, max_attempts: 3)
    |> Oban.insert()

    :ok
  end
end
