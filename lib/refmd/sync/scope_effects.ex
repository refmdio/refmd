defmodule Refmd.Sync.ScopeEffects do
  @moduledoc """
  Post-storage side effects triggered after `Refmd.Sync.ScopeServer` commits a
  batch of objects: creator quota sync, deleted-workspace cleanup (with 24h
  grace period for v2 federated workspaces), security notices, membership change
  fan-out, full-mesh S2S outbox enqueue, peer reconciliation, and PubSub
  broadcasts.
  """

  alias Refmd.Federation.{Outbox, PeerStore}
  alias Refmd.Protocol
  alias Refmd.Sync.{Events, MaintenanceQueue, ObjectType, Quotas}

  require ObjectType

  @doc "Runs post-commit quota sync, PubSub broadcasts, federation fan-out, and workspace deletion cleanup."
  def after_store(state, positions, objects, admitted, origin_server \\ nil, opts \\ []) do
    sync_creator(state, admitted)
    broadcast(state, positions, objects, admitted)
    federate(state, objects, admitted, origin_server, opts)
    cleanup_if_deleted(state, admitted)
  end

  defp sync_creator(%{kind: :workspace, view: view, id: workspace}, admitted)
       when view != nil do
    auth_types = ObjectType.authorization_types()

    if Enum.any?(admitted, &(&1.object_type in auth_types)) do
      case Protocol.federated_workspace_view_state(view) do
        %{deleted: false, members: members} ->
          Quotas.sync_creator(workspace, Events.owners_from_members(members))

        _ ->
          :ok
      end
    end
  end

  defp sync_creator(_state, _admitted), do: :ok

  defp federate(
         %{kind: :workspace, view: view, id: workspace},
         objects,
         admitted,
         origin_server,
         opts
       )
       when view != nil do
    if Keyword.get(opts, :importing, false) do
      :ok
    else
      auth_types = ObjectType.authorization_types()

      # Capture peers BEFORE reconciliation so peers whose last member was just
      # removed (`RemoveMember`) still receive the removal entry, while newly
      # added peers (`AddMember` / `AcceptInvite`) are also included via post-reconcile
      # `workspace_federation_peers`.
      pre_peers =
        if Enum.any?(admitted, &(&1.object_type in auth_types)) do
          peers_before = PeerStore.list_peers(workspace)
          PeerStore.reconcile_peers_and_leave(workspace, view, opts)
          peers_before
        else
          []
        end

      Outbox.enqueue_workspace_objects(workspace, objects, origin_server, pre_peers)
    end
  end

  defp federate(%{kind: :account, id: account}, objects, _admitted, origin_server, _opts) do
    records =
      for {ObjectType.account_record(), bytes} <- objects, do: bytes

    if records != [] do
      Outbox.enqueue_account_records(account, records, origin_server)
    end
  end

  defp federate(_state, _objects, _admitted, _origin_server, _opts), do: :ok

  defp cleanup_if_deleted(%{kind: :workspace, view: view, id: workspace}, admitted)
       when view != nil do
    auth_types = ObjectType.authorization_types()

    if Enum.any?(admitted, &(&1.object_type in auth_types)) do
      view_state = Protocol.federated_workspace_view_state(view)

      if view_state.deleted do
        # Federated v2 workspaces defer physical content wipe by 24h so a
        # concurrent higher-tier RemoveMember reversing DeleteWorkspace cannot
        # destroy data.
        schedule_in = if view_state.is_v2, do: 24 * 60 * 60, else: 0
        MaintenanceQueue.schedule_deleted_workspace_cleanup(workspace, schedule_in)
      end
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
    auth_types = ObjectType.authorization_types()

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
      auth_entries = Enum.filter(admitted, &(&1.object_type in auth_types))

      if auth_entries != [] do
        affected =
          case state.view && Protocol.federated_workspace_view_state(state.view) do
            %{deleted: true, members: members} ->
              Enum.map(members, &elem(&1, 0))

            _ ->
              Enum.flat_map(auth_entries, & &1.accounts)
          end

        affected
        |> Enum.uniq()
        |> Events.memberships_changed()
      end

      admitted
      |> Enum.filter(
        &(&1.object_type in [ObjectType.notification(), ObjectType.notification_v2()] and
            is_binary(&1.recipient_account))
      )
      |> Enum.map(& &1.recipient_account)
      |> Enum.uniq()
      |> Enum.each(&Refmd.Push.notify_account/1)
    end

    if state.kind == :account do
      notify_security_changes(state.id, objects)

      if Enum.any?(objects, fn {type, _} -> type == ObjectType.enrollment_request() end) do
        Refmd.Push.notify_account(state.id)
      end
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
