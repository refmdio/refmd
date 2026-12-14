defmodule Refmd.Sync.Trash do
  @moduledoc """
  Workspace trash markers and retention-period purge operations (`docs/sync.md`,
  section 8.4).
  """

  import Ecto.Query

  alias Refmd.Repo
  alias Refmd.Sync.{Objects, Retention, TrashedResource}

  @doc "The PubSub topic announcing trash-state updates for `workspace`."
  def topic(workspace), do: "trash:" <> Base.url_encode64(workspace, padding: false)

  @doc "Returns all currently trashed resources of `workspace` in order."
  def list(workspace) do
    from(t in "trashed_resources",
      where: t.workspace == ^workspace,
      order_by: t.trashed_at,
      select: {t.resource, t.trashed_at, t.trashed_by}
    )
    |> Repo.all()
    |> Enum.map(fn {resource, since, by} ->
      %{
        resource: resource,
        since_ms: since |> to_datetime() |> DateTime.to_unix(:millisecond),
        by: by
      }
    end)
  end

  @doc "Applies a verified `:trash`, `:restore`, or `:purge` operation and broadcasts."
  def apply_operation(operation, workspace, resource, account)
      when operation in [:trash, :restore, :purge] do
    if Objects.resource_exists?(workspace, resource) do
      do_apply(operation, workspace, resource, account)
      Phoenix.PubSub.broadcast(Refmd.PubSub, topic(workspace), :trash_state)
      :ok
    else
      {:error, :not_found}
    end
  end

  defp do_apply(:trash, workspace, resource, account) do
    %TrashedResource{}
    |> TrashedResource.changeset(%{
      workspace: workspace,
      resource: resource,
      trashed_by: account
    })
    |> Repo.insert!(on_conflict: :nothing, conflict_target: [:workspace, :resource])
  end

  defp do_apply(:restore, workspace, resource, _account) do
    from(t in "trashed_resources", where: t.workspace == ^workspace and t.resource == ^resource)
    |> Repo.delete_all()
  end

  defp do_apply(:purge, workspace, resource, _account) do
    trashed? =
      from(t in "trashed_resources", where: t.workspace == ^workspace and t.resource == ^resource)
      |> Repo.exists?()

    if trashed?, do: Retention.delete_resource(workspace, resource)
  end

  defp to_datetime(%DateTime{} = value), do: value
  defp to_datetime(%NaiveDateTime{} = value), do: DateTime.from_naive!(value, "Etc/UTC")
end
