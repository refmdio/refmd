defmodule Refmd.Sync.RetentionTest do
  use RefmdWeb.ChannelCase, async: false

  import Ecto.Query

  alias Refmd.Repo
  alias Refmd.Sync.{Retention, Scopes}
  alias RefmdWeb.{SocketToken, UserSocket}

  setup do
    File.rm_rf!(Application.fetch_env!(:refmd, Refmd.Storage)[:root])
    scenario = Refmd.ScenarioFixtures.sync_scenario()
    owner = Base.decode64!(scenario["owner"])

    # The share link step brings the authorization state that the fixture's
    # signed requests refer to.
    for index <- [0, 1, 2, 3, 4, 5, 9] do
      step = Enum.at(scenario["steps"], index)
      kind = String.to_existing_atom(step["scope"])
      id = Base.decode64!(step["id"])
      principal = if kind == :account, do: id, else: owner
      assert {:ok, _} = Scopes.submit(kind, id, Base.decode64!(step["submission"]), principal)
    end

    requests = scenario["requests"]
    Application.put_env(:refmd, :clock, requests["created"])
    on_exit(fn -> Application.delete_env(:refmd, :clock) end)

    %{
      requests: Map.new(requests, fn {name, value} -> {name, decode_request(value)} end),
      owner: owner,
      member: Base.decode64!(scenario["member"]),
      workspace: Base.decode64!(scenario["workspace"]),
      resource: Base.decode64!(scenario["resource"])
    }
  end

  defp decode_request(value) when is_binary(value), do: Base.decode64!(value)
  defp decode_request(value), do: value

  defp live_objects(workspace, resource) do
    from(o in "objects",
      where: o.scope_id == ^workspace and o.resource_id == ^resource and is_nil(o.deleted_at),
      select: o.object_type
    )
    |> Repo.all()
  end

  defp join!(account, workspace) do
    user =
      case Refmd.Accounts.get_user_by_account(account) do
        {:ok, user} -> user
        _ -> Refmd.AccountsFixtures.bound_user_fixture(account)
      end

    {:ok, socket} = connect(UserSocket, %{}, connect_info: %{auth_token: SocketToken.issue(user)})

    {:ok, _, channel} =
      subscribe_and_join(
        socket,
        "workspace:" <> Base.url_encode64(workspace, padding: false),
        %{}
      )

    channel
  end

  test "trashed resources are deleted after the trash retention period", context do
    %{member: member, workspace: workspace, resource: resource, requests: requests} = context
    assert [25] = live_objects(workspace, resource)

    # The editor role holds delete but not purge, and a request is accepted
    # once.
    channel = join!(member, workspace)
    ref = push(channel, "trash", {:binary, requests["member_trash"]})
    assert_reply ref, :ok, %{}
    ref = push(channel, "trash", {:binary, requests["member_trash"]})
    assert_reply ref, :error, %{reason: "replayed"}
    ref = push(channel, "purge", {:binary, requests["member_purge"]})
    assert_reply ref, :error, %{reason: "forbidden"}

    # A request for one operation is not accepted as another.
    ref = push(channel, "restore", {:binary, requests["owner_trash"]})
    assert_reply ref, :error, %{reason: "invalid"}

    Retention.run(DateTime.utc_now())
    assert [25] = live_objects(workspace, resource)

    Retention.run(DateTime.add(DateTime.utc_now(), 31, :day))
    assert [] = live_objects(workspace, resource)

    # The deleted object keeps its position, and catch-up skips it.
    assert Repo.exists?(
             from(o in "objects", where: o.scope_id == ^workspace and o.resource_id == ^resource)
           )
  end

  test "members see the trash state with the account that set it", context do
    %{member: member, owner: owner, workspace: workspace, resource: resource} = context
    owner_channel = join!(owner, workspace)
    assert_push "trash_state", %{trashed: []}

    channel = join!(member, workspace)
    assert_push "trash_state", %{trashed: []}
    ref = push(channel, "trash", {:binary, context.requests["member_trash"]})
    assert_reply ref, :ok, %{}

    encoded = Base.url_encode64(resource, padding: false)
    by = Base.url_encode64(member, padding: false)
    assert_push "trash_state", %{trashed: [%{resource: ^encoded, by: ^by, since: since}]}
    assert is_integer(since)
    _ = owner_channel

    # Requests outside the window of their creation time are refused.
    Application.put_env(:refmd, :clock, context.requests["created"] + 600_000)
    ref = push(channel, "restore", {:binary, context.requests["owner_restore"]})
    assert_reply ref, :error, %{reason: "expired"}
  end

  test "owners purge resources in the trash at once", context do
    %{owner: owner, workspace: workspace, resource: resource, requests: requests} = context
    channel = join!(owner, workspace)
    ref = push(channel, "purge", {:binary, requests["owner_purge"]})
    assert_reply ref, :ok, %{}
    assert [25] = live_objects(workspace, resource), "only trashed resources are purged"

    ref = push(channel, "trash", {:binary, requests["owner_trash"]})
    assert_reply ref, :ok, %{}
    ref = push(channel, "purge", {:binary, requests["owner_purge_again"]})
    assert_reply ref, :ok, %{}
    assert [] = live_objects(workspace, resource)
  end

  test "update batches covered by the base snapshot are deleted after the history period",
       context do
    %{member: member, workspace: workspace, resource: resource} = context
    scenario = Refmd.ScenarioFixtures.sync_scenario()
    snapshot = Base.decode64!(scenario["snapshot"])
    assert {:ok, [_]} = Scopes.submit(:workspace, workspace, snapshot, member)

    Retention.run(DateTime.utc_now())
    assert Enum.sort(live_objects(workspace, resource)) == [25, 26]

    Retention.run(DateTime.add(DateTime.utc_now(), 366, :day))
    assert live_objects(workspace, resource) == [26]
  end

  test "notifications and enrollment messages are deleted after 30 days", %{workspace: workspace} do
    now = DateTime.utc_now()

    insert = fn kind, type, position ->
      Repo.insert_all("objects", [
        %{
          scope_kind: kind,
          scope_id: workspace,
          position: position,
          object_type: type,
          bytes: "x",
          digest: :crypto.hash(:sha384, "x#{position}"),
          stored_at: now
        }
      ])
    end

    insert.("workspace", 30, 1000)
    insert.("account", 4, 1001)
    insert.("account", 6, 1002)

    live = fn ->
      from(o in "objects",
        where: o.position >= 1000 and is_nil(o.deleted_at),
        select: o.object_type,
        order_by: o.position
      )
      |> Repo.all()
    end

    Retention.run(DateTime.add(now, 29, :day))
    assert live.() == [30, 4, 6]

    # Account secrets transfers are kept.
    Retention.run(DateTime.add(now, 31, :day))
    assert live.() == [6]
  end

  test "cleanup_deleted_workspace frees content immediately and retention purges tombstone after 30 days",
       %{owner: owner, workspace: workspace, resource: resource} do
    now = DateTime.utc_now()
    assert [25] = live_objects(workspace, resource)
    usage_before = Refmd.Sync.Quotas.account_usage(owner)

    assert :ok = Retention.cleanup_deleted_workspace(workspace, now)
    assert [] = live_objects(workspace, resource)

    # Deleted workspace is excluded from creator's account quota immediately.
    assert Refmd.Sync.Quotas.account_usage(owner) < usage_before

    # State objects (authorization log tombstone) remain during the 30-day grace window.
    assert Repo.exists?(
             from(s in "scopes", where: s.kind == "workspace" and s.scope_id == ^workspace)
           )

    Retention.run(DateTime.add(now, 29, :day))

    assert Repo.exists?(
             from(s in "scopes", where: s.kind == "workspace" and s.scope_id == ^workspace)
           )

    # After 30 days, tombstone and scope row are permanently purged.
    Retention.run(DateTime.add(now, 31, :day))

    refute Repo.exists?(
             from(s in "scopes", where: s.kind == "workspace" and s.scope_id == ^workspace)
           )

    refute Repo.exists?(
             from(o in "objects", where: o.scope_kind == "workspace" and o.scope_id == ^workspace)
           )
  end

  test "enforces 24h deferred grace window for v2 workspaces and allows v1 immediately", %{
    workspace: workspace
  } do
    now = DateTime.utc_now()
    assert Retention.Cleanup.ready_for_deleted_cleanup?(workspace, false, now)
    # Freshly stored auth entry -> within 24h grace window -> false
    refute Retention.Cleanup.ready_for_deleted_cleanup?(workspace, true, now)
    # After 25 hours -> true
    future = DateTime.add(now, 25 * 3600, :second)
    assert Retention.Cleanup.ready_for_deleted_cleanup?(workspace, true, future)
    # Empty workspace with no auth entries -> true
    assert Retention.Cleanup.ready_for_deleted_cleanup?(
             :crypto.strong_rand_bytes(16),
             true,
             now
           )
  end

  test "clamps retention periods, runs Oban perform worker, and cleans expired federation records" do
    assert Retention.period(:trash_days, 0) == 1
    assert Retention.period(:trash_days, 10_000) == 365
    assert Retention.period(:history_days, 0) == 1
    assert Retention.period(:history_days, 100_000) == 3650

    ws = :crypto.strong_rand_bytes(16)
    assert :ok = Retention.schedule_deleted_workspace_cleanup(ws, 0)

    assert :ok =
             Retention.perform(%Oban.Job{
               args: %{
                 "action" => "cleanup_deleted_workspace",
                 "workspace" => Refmd.ScenarioFixtures.id64(ws)
               }
             })

    assert :ok =
             Retention.perform(%Oban.Job{
               args: %{"action" => "cleanup_deleted_workspace", "workspace" => "not-valid-b64!"}
             })

    assert :ok = Retention.perform(%Oban.Job{args: %{}})

    tmp_ws = :crypto.strong_rand_bytes(16)
    assert :ok = Refmd.Federation.Sync.register_peer(tmp_ws, "peer.example")
    assert :ok = Refmd.Federation.Sync.delete_workspace(tmp_ws)
    assert :ok = Refmd.Federation.Sync.delete_expired_records(DateTime.utc_now())
    assert :ok = Retention.Cleanup.delete_expired_deleted_workspaces(DateTime.utc_now())
    assert :ok = Retention.Cleanup.delete_unreferenced_chunks(DateTime.utc_now())
  end

  test "delete_resource removes attachment chunks and delete_unreferenced_chunks enforces 24h cutoff boundary",
       %{owner: owner, workspace: workspace, resource: resource} do
    scenario = Refmd.ScenarioFixtures.sync_scenario()
    att = scenario["attachment"]
    att_id = Base.decode64!(att["id"])
    [chunk_b64] = att["chunks"]
    chunk_bytes = Base.decode64!(chunk_b64)
    manifest_sub = Base.decode64!(att["submission"])

    assert :ok = Refmd.Sync.Attachments.put_chunk(workspace, att_id, 0, chunk_bytes, owner)
    assert {:ok, [_]} = Scopes.submit(:workspace, workspace, manifest_sub, owner)

    # Unreferenced orphan chunks: one older than 24h (deleted), one newer (kept)
    now = DateTime.utc_now()
    old_att = :crypto.strong_rand_bytes(16)
    new_att = :crypto.strong_rand_bytes(16)
    assert :ok = Refmd.Sync.Attachments.put_chunk(workspace, old_att, 0, "old-chunk", owner)
    assert :ok = Refmd.Sync.Attachments.put_chunk(workspace, new_att, 0, "new-chunk", owner)

    from(c in "attachment_chunks", where: c.attachment == ^old_att)
    |> Repo.update_all(set: [uploaded_at: DateTime.add(now, -25 * 3600, :second)])

    assert :ok = Retention.Cleanup.delete_unreferenced_chunks(now)
    assert {:error, :not_found} = Refmd.Sync.Attachments.get_chunk(workspace, old_att, 0)
    assert {:ok, "new-chunk"} = Refmd.Sync.Attachments.get_chunk(workspace, new_att, 0)

    # delete_resource deletes referenced attachment chunks + marks resource objects deleted
    assert :ok = Retention.Cleanup.delete_resource(workspace, resource)
    assert {:error, :not_found} = Refmd.Sync.Attachments.get_chunk(workspace, att_id, 0)
    assert [] = live_objects(workspace, resource)

    # ServerRequests rejects malformed bytes (:invalid)
    assert {:error, :invalid} =
             Refmd.Sync.ServerRequests.accept(:crypto.strong_rand_bytes(16), <<1, 2, 3>>)

    assert {:error, :invalid} = Refmd.Sync.ServerRequests.accept(workspace, <<1, 2, 3>>)
  end

  test "covers MaintenanceQueue defaults, Trash transitions, Cluster modes, ApiHelpers, and ChannelLimits boundaries",
       %{owner: owner, workspace: workspace, resource: resource} do
    alias Refmd.Sync.{MaintenanceQueue, Trash}
    alias RefmdWeb.{ApiHelpers, ChannelLimits}

    # MaintenanceQueue arity-1 default schedule_in and last_local_member_left enqueue
    ws = :crypto.strong_rand_bytes(16)
    assert :ok = MaintenanceQueue.schedule_deleted_workspace_cleanup(ws)
    assert :ok = MaintenanceQueue.schedule_last_local_member_left(ws)

    # Trash lifecycle (:not_found on missing resource, :trash -> list -> :restore -> :trash -> :purge)
    missing = :crypto.strong_rand_bytes(16)
    assert {:error, :not_found} = Trash.apply_operation(:trash, workspace, missing, owner)
    assert :ok = Trash.apply_operation(:trash, workspace, resource, owner)
    assert [%{resource: ^resource, by: ^owner}] = Trash.list(workspace)
    assert :ok = Trash.apply_operation(:restore, workspace, resource, owner)
    assert [] = Trash.list(workspace)
    assert :ok = Trash.apply_operation(:trash, workspace, resource, owner)
    assert :ok = Trash.apply_operation(:purge, workspace, resource, owner)

    # Cluster.mode/0 equivalence partitions and disabled start/0
    prev_strategy = Application.get_env(:refmd, :cluster_strategy)
    prev_query = Application.get_env(:refmd, :dns_cluster_query)

    try do
      Application.delete_env(:refmd, :cluster_strategy)
      Application.delete_env(:refmd, :dns_cluster_query)
      assert Refmd.Cluster.mode() == :disabled
      assert Refmd.Cluster.start() == :ok

      Application.put_env(:refmd, :cluster_strategy, :postgres)
      assert Refmd.Cluster.mode() == :postgres

      Application.delete_env(:refmd, :cluster_strategy)
      Application.put_env(:refmd, :dns_cluster_query, "refmd.headless.local")
      assert Refmd.Cluster.mode() == {:dns, "refmd.headless.local"}
    after
      if prev_strategy,
        do: Application.put_env(:refmd, :cluster_strategy, prev_strategy),
        else: Application.delete_env(:refmd, :cluster_strategy)

      if prev_query,
        do: Application.put_env(:refmd, :dns_cluster_query, prev_query),
        else: Application.delete_env(:refmd, :dns_cluster_query)
    end

    # ApiHelpers encoding, ISO formatting, non-binary workspace_manager, and HTTP error helpers
    assert ApiHelpers.encode_id(nil) == nil
    assert ApiHelpers.encode_id(<<0::128>>) == "AAAAAAAAAAAAAAAAAAAAAA"
    assert is_binary(ApiHelpers.to_iso(~U[2026-12-27 00:00:00Z]))
    assert is_binary(ApiHelpers.to_iso(~N[2026-12-27 00:00:00]))
    assert ApiHelpers.to_iso(nil) == nil
    assert {:error, :invalid} = ApiHelpers.workspace_manager(%Plug.Conn{}, nil)

    base_conn = Phoenix.ConnTest.build_conn()
    assert ApiHelpers.bad_request(base_conn).status == 400
    assert ApiHelpers.forbidden(base_conn).status == 403
    assert ApiHelpers.not_found(base_conn).status == 404
    assert ApiHelpers.too_large(base_conn).status == 413
    assert ApiHelpers.rate_limited(base_conn).status == 429
    assert ApiHelpers.unprocessable(base_conn, :conflict).status == 422
    assert ApiHelpers.unprocessable(base_conn, "custom_reason").status == 422

    # ChannelLimits: child_spec, nil transport fallback, and @max_creating = 4 boundary
    assert %{id: ChannelLimits} = ChannelLimits.child_spec([])
    assert :ok = ChannelLimits.admit(%Phoenix.Socket{transport_pid: nil}, :creating)

    transport = spawn(fn -> Process.sleep(5_000) end)

    try do
      socket = %Phoenix.Socket{transport_pid: transport}

      for _ <- 1..4 do
        assert :ok = ChannelLimits.admit(socket, :creating)
      end

      assert {:error, :limit} = ChannelLimits.admit(socket, :creating)
      assert :ok = ChannelLimits.admit(socket, :joined)
    after
      Process.exit(transport, :kill)
    end
  end
end
