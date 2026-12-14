defmodule Refmd.Sync.ScopeEffects do
  @moduledoc """
  Post-storage side effects triggered after `Refmd.Sync.ScopeServer` commits a
  batch of objects: creator quota sync, deleted-workspace cleanup, security
  notices, membership change fan-out, and PubSub broadcasts.
  """

  alias Refmd.Protocol
  alias Refmd.Sync.{Events, ObjectType, Quotas}

  require ObjectType

  @doc "Runs post-commit quota sync, PubSub broadcasts, and workspace deletion cleanup."
  def after_store(state, positions, objects, admitted) do
    sync_creator(state, admitted)
    broadcast(state, positions, objects, admitted)
    cleanup_if_deleted(state, admitted)
  end

  defp sync_creator(%{kind: :workspace, view: view, id: workspace}, admitted)
       when view != nil do
    if Enum.any?(admitted, &(&1.object_type == ObjectType.authorization_entry())) do
      case Protocol.workspace_view_state(view) do
        %{deleted: false, members: members} ->
          Quotas.sync_creator(workspace, Events.owners_from_members(members))

        _ ->
          :ok
      end
    end
  end

  defp sync_creator(_state, _admitted), do: :ok

  defp cleanup_if_deleted(%{kind: :workspace, view: view, id: workspace}, admitted)
       when view != nil do
    if Enum.any?(admitted, &(&1.object_type == ObjectType.authorization_entry())) and
         Protocol.workspace_view_state(view).deleted do
      %{
        "action" => "cleanup_deleted_workspace",
        "workspace" => Base.url_encode64(workspace, padding: false)
      }
      |> Oban.Job.new(worker: "Refmd.Sync.Retention", queue: :maintenance, max_attempts: 3)
      |> Oban.insert()
    end
  end

  defp cleanup_if_deleted(_state, _admitted), do: :ok

  # Devices added or removed, and identity keys replaced, after the records
  # that create the account (its first authority record and first device).
  defp notify_security_changes(account, objects) do
    kinds =
      for {ObjectType.account_record(), bytes} <- objects,
          {kind, sequence} <- [Protocol.account_record_kind(bytes)],
          sequence > 1,
          do: kind

    Refmd.Accounts.SecurityNotice.schedule(account, kinds)
  end

  defp broadcast(state, positions, objects, admitted) do
    stored_at = System.system_time(:millisecond)

    entries =
      [positions, objects, admitted]
      |> Enum.zip()
      |> Enum.map(fn {position, {type, bytes}, summary} ->
        %{position: position, stored_at: stored_at, type: type, bytes: bytes, summary: summary}
      end)

    Phoenix.PubSub.broadcast(
      Refmd.PubSub,
      Events.scope_topic(state.kind, state.id),
      {:stored, entries}
    )

    if state.kind == :workspace do
      auth_entries = Enum.filter(admitted, &(&1.object_type == ObjectType.authorization_entry()))

      if auth_entries != [] do
        affected =
          case state.view && Protocol.workspace_view_state(state.view) do
            %{deleted: true, members: members} ->
              Enum.map(members, &elem(&1, 0))

            _ ->
              Enum.flat_map(auth_entries, & &1.accounts)
          end

        affected
        |> Enum.uniq()
        |> Events.memberships_changed()
      end
    end

    if state.kind == :account do
      notify_security_changes(state.id, objects)
    end

    if state.kind == :account and
         Enum.any?(objects, fn {type, _} -> type == ObjectType.account_record() end) do
      Phoenix.PubSub.broadcast(
        Refmd.PubSub,
        Events.account_log_topic(state.id),
        {:account_updated, state.id}
      )
    end
  end
end
