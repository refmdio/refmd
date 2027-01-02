defmodule Refmd.Sync.Retention do
  @moduledoc """
  Deletion under the retention rules of `docs/sync.md`, section 8.3, and of
  resources that are purged or have been in the trash for longer than the
  trash retention period.

  A deleted object keeps its row, without its bytes, so that its position and
  header sequence number remain recorded.
  """

  use Oban.Worker, queue: :maintenance, max_attempts: 3

  import Ecto.Query

  alias Refmd.{Protocol, Repo}
  alias Refmd.Federation.Sync.RemovalProofs
  alias Refmd.Sync.{MaintenanceQueue, Scopes}
  alias Refmd.Sync.Retention.Cleanup

  @day_ms 24 * 60 * 60 * 1000

  @default_bounds %{
    trash_days: %{min: 1, max: 365, default: 30},
    history_days: %{min: 1, max: 3650, default: 365}
  }

  @doc """
  The operator's bounds and defaults of retention periods, from
  `config :refmd, Refmd.Sync.Retention, trash_days: %{min:, max:, default:},
  history_days: ...`.
  """
  def bounds do
    configured = Map.new(Application.get_env(:refmd, __MODULE__, []))

    Map.merge(@default_bounds, configured, fn _key, default, value ->
      Map.merge(default, Map.new(value))
    end)
  end

  @doc "A workspace's period, clamped to the operator's bounds."
  def period(kind, days) do
    %{min: min, max: max} = Map.fetch!(bounds(), kind)
    days |> max(min) |> min(max)
  end

  @doc "Schedules asynchronous cleanup of a deleted workspace's storage and dependents."
  def schedule_deleted_workspace_cleanup(workspace, schedule_in \\ 0) do
    MaintenanceQueue.schedule_deleted_workspace_cleanup(workspace, schedule_in)
  end

  @impl Oban.Worker
  def perform(%Oban.Job{
        args: %{"action" => "last_local_member_left", "workspace" => encoded}
      }) do
    case Base.url_decode64(encoded, padding: false) do
      {:ok, workspace} ->
        RemovalProofs.handle_last_local_member_left(workspace)
        :ok

      :error ->
        :ok
    end
  end

  def perform(%Oban.Job{
        args: %{"action" => "cleanup_deleted_workspace", "workspace" => encoded}
      }) do
    case Base.url_decode64(encoded, padding: false) do
      {:ok, workspace} ->
        # Re-check that the workspace is still deleted after any deferred grace window.
        still_deleted? =
          case Scopes.view(:workspace, workspace) do
            {:ok, view} when view != nil -> Protocol.federated_workspace_view_state(view).deleted
            _ -> true
          end

        if still_deleted?, do: cleanup_deleted_workspace(workspace)
        :ok

      :error ->
        :ok
    end
  end

  def perform(_job) do
    run(DateTime.utc_now())
    :ok
  end

  @doc "Applies every retention rule as of `now`."
  def run(now) do
    workspaces =
      from(s in "scopes",
        where: s.kind == "workspace" and is_nil(s.deleted_at),
        select: s.scope_id
      )
      |> Repo.all()

    Enum.each(workspaces, &run_workspace(&1, now))
    Cleanup.delete_expired_deleted_workspaces(now)
    Cleanup.delete_unreferenced_chunks(now)
    Cleanup.delete_messages(now)
    Refmd.Federation.State.delete_expired_records(now)
    Refmd.Accounts.purge_unconfirmed_users(DateTime.add(now, -@day_ms, :millisecond))
    prune_expired_auth_rows(now)
    :ok
  end

  defp prune_expired_auth_rows(now) do
    from(t in "tokens", where: t.expires_at <= ^now) |> Repo.delete_all()
    from(s in "dbsc_sessions", where: s.expires_at <= ^now) |> Repo.delete_all()
    from(c in "login_codes", where: c.expires_at <= ^now) |> Repo.delete_all()
    :ok
  end

  @doc "Deletes every object and attachment chunk of a resource."
  def delete_resource(workspace, resource), do: Cleanup.delete_resource(workspace, resource)

  @doc """
  Frees content storage, attachments, publications, invitations, guests, and
  trash markers for a workspace that has been deleted via `DeleteWorkspace`,
  while keeping its authorization log tombstone for offline devices to verify
  during the retention grace window. Safe to call from inside `ScopeServer`.
  """
  def cleanup_deleted_workspace(workspace, now \\ DateTime.utc_now()) do
    Cleanup.cleanup_deleted_workspace(workspace, now)
  end

  @doc """
  Permanently purges a workspace's scope row, all stored objects, attachments,
  publications, invitations, guests, and trash markers.
  """
  def purge_workspace(workspace), do: Cleanup.purge_workspace(workspace)

  @doc """
  Cleans up an account's scope after account deletion or cryptographic reset:
  keeps minimal public `account_record` objects if any active workspace still
  references its historical signatures; purges everything else, or purges the
  entire scope when no active workspace references it.
  """
  def cleanup_account_scope(account) when is_binary(account) do
    Cleanup.cleanup_account_scope(account)
  end

  defp run_workspace(workspace, now) do
    with {:ok, view} when view != nil <- Scopes.view(:workspace, workspace) do
      state = Protocol.federated_workspace_view_state(view)

      if state.deleted do
        if Cleanup.ready_for_deleted_cleanup?(workspace, state.is_v2, now) do
          cleanup_deleted_workspace(workspace, now)
        end
      else
        history_days = period(:history_days, state.history_retention_days)
        trash_days = period(:trash_days, state.trash_retention_days)
        history_cutoff = DateTime.add(now, -history_days * @day_ms, :millisecond)
        trash_cutoff = DateTime.add(now, -trash_days * @day_ms, :millisecond)

        for resource <- Cleanup.resources_with_snapshots(workspace) do
          Cleanup.compact(view, workspace, resource, history_cutoff)
        end

        from(t in "trashed_resources",
          where: t.workspace == ^workspace and t.trashed_at < ^trash_cutoff,
          select: t.resource
        )
        |> Repo.all()
        |> Enum.each(&delete_resource(workspace, &1))
      end
    end
  end
end
