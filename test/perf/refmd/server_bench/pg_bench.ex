defmodule Refmd.Perf.ServerBench.PgBench do
  @moduledoc false
  # PostgreSQL query-plan (`EXPLAIN (ANALYZE, FORMAT JSON)`) and index-invariant
  # benchmarks against realistic multi-workspace `objects` tables.

  import Ecto.Query

  alias Refmd.Perf.ServerBench.Helpers
  alias Refmd.Repo
  alias Refmd.Sync.{Memberships, Objects, ScopeStore}
  alias Refmd.Sync.Retention.Cleanup

  def run(account, row_count, workspace_count) do
    seeded_ws = :crypto.strong_rand_bytes(16)
    seeded_res = :crypto.strong_rand_bytes(16)
    target_res = :crypto.strong_rand_bytes(16)
    seeded_signer = :crypto.strong_rand_bytes(48)
    seeded_acct = :crypto.strong_rand_bytes(16)
    extra_workspaces = for _ <- 1..workspace_count, do: :crypto.strong_rand_bytes(16)
    now = DateTime.utc_now()

    try do
      seed_objects(
        seeded_ws,
        seeded_res,
        target_res,
        seeded_signer,
        seeded_acct,
        row_count,
        extra_workspaces,
        now
      )

      bench_duplicate_index(seeded_ws, seeded_res, seeded_signer, row_count)
      bench_metadata_page(seeded_ws, row_count)
      bench_memberships_list(account, seeded_acct, row_count, workspace_count)
      bench_workspace_principals(seeded_ws, seeded_acct, row_count)
      bench_resource_page_cold(seeded_ws, seeded_acct, target_res, row_count)
      bench_ephemeral_cleanup_scan(now, row_count, workspace_count)
    after
      cleanup_seeded([seeded_ws | extra_workspaces])
    end
  end

  defp seed_objects(ws, res, target_res, signer, acct, count, extra_workspaces, now) do
    expired_at = DateTime.add(now, -31, :day)
    payload_4k = :binary.copy(<<0xA5, 0x5A, 0x3C, 0xC3>>, 1024)

    all_scopes =
      [%{kind: "workspace", scope_id: ws, last_position: count, bytes: count * 4096}] ++
        Enum.map(extra_workspaces, fn ews ->
          %{kind: "workspace", scope_id: ews, last_position: 1, bytes: 4096}
        end)

    Repo.insert_all("scopes", all_scopes, on_conflict: :nothing)

    extra_auth_rows =
      extra_workspaces
      |> Enum.with_index(1)
      |> Enum.map(fn {ews, idx} ->
        %{
          scope_kind: "workspace",
          scope_id: ews,
          position: 1,
          object_type: 32,
          bytes: payload_4k,
          digest: :crypto.hash(:sha256, <<ews::binary, idx::64>>),
          stored_at: now,
          resource_id: nil,
          resource_ids: [],
          signer_certificate: nil,
          header_sequence: nil,
          account_ids: [acct]
        }
      end)

    Repo.insert_all("objects", extra_auth_rows)

    1..count
    |> Stream.chunk_every(500)
    |> Enum.each(fn chunk ->
      rows =
        Enum.map(chunk, fn pos ->
          cond do
            pos == 1 ->
              %{
                scope_kind: "workspace",
                scope_id: ws,
                position: pos,
                object_type: 32,
                bytes: payload_4k,
                digest: :crypto.hash(:sha256, <<ws::binary, pos::64>>),
                stored_at: now,
                resource_id: nil,
                resource_ids: [],
                signer_certificate: nil,
                header_sequence: nil,
                account_ids: [acct]
              }

            pos == count - 2 ->
              %{
                scope_kind: "workspace",
                scope_id: ws,
                position: pos,
                object_type: 45,
                bytes: payload_4k,
                digest: :crypto.hash(:sha256, <<ws::binary, pos::64>>),
                stored_at: expired_at,
                resource_id: nil,
                resource_ids: [],
                signer_certificate: nil,
                header_sequence: nil,
                account_ids: []
              }

            pos == count - 1 ->
              %{
                scope_kind: "workspace",
                scope_id: ws,
                position: pos,
                object_type: 45,
                bytes: payload_4k,
                digest: :crypto.hash(:sha256, <<ws::binary, pos::64>>),
                stored_at: now,
                resource_id: nil,
                resource_ids: [],
                signer_certificate: nil,
                header_sequence: nil,
                account_ids: []
              }

            pos == count ->
              %{
                scope_kind: "workspace",
                scope_id: ws,
                position: pos,
                object_type: 41,
                bytes: payload_4k,
                digest: :crypto.hash(:sha256, <<ws::binary, pos::64>>),
                stored_at: now,
                resource_id: target_res,
                resource_ids: [target_res],
                signer_certificate: signer,
                header_sequence: 1,
                account_ids: []
              }

            true ->
              %{
                scope_kind: "workspace",
                scope_id: ws,
                position: pos,
                object_type: 41,
                bytes: payload_4k,
                digest: :crypto.hash(:sha256, <<ws::binary, pos::64>>),
                stored_at: now,
                resource_id: res,
                resource_ids: [res],
                signer_certificate: signer,
                header_sequence: pos,
                account_ids: []
              }
          end
        end)

      Repo.insert_all("objects", rows)
    end)

    Repo.query!("ANALYZE objects")
  end

  defp cleanup_seeded(workspaces) do
    Repo.delete_all(
      from(o in "objects", where: o.scope_kind == "workspace" and o.scope_id in ^workspaces)
    )

    Repo.delete_all(
      from(s in "scopes", where: s.kind == "workspace" and s.scope_id in ^workspaces)
    )
  end

  defp assert_index_plan!(name, plan_info) do
    if plan_info.seq_scan do
      raise "#{name} triggered a PostgreSQL Seq Scan: #{inspect(plan_info)}"
    end

    if plan_info.rows_filtered > 10 do
      raise "#{name} filtered #{plan_info.rows_filtered} rows (> 10): #{inspect(plan_info)}"
    end
  end

  defp bench_duplicate_index(ws, res, signer, row_count) do
    state = %{kind: :workspace, id: ws}
    fake_obj = {41, <<1, 2, 3, 4>>}

    admitted = [
      %{
        header_sequence: row_count + 1,
        resources: [res],
        signer_certificate: signer
      }
    ]

    {_, captured} =
      Helpers.capture_sql_queries(fn ->
        _ = ScopeStore.duplicate_index(state, [fake_obj], admitted)
      end)

    samples =
      for _ <- 1..25 do
        Helpers.time_ms(fn ->
          nil = ScopeStore.duplicate_index(state, [fake_obj], admitted)
        end)
      end

    plan_info = Helpers.explain_objects_selects(captured)
    assert_index_plan!("server.pg_duplicate_index", plan_info)

    Helpers.emit(
      "server.pg_duplicate_index",
      "ScopeStore.duplicate_index/3 (N rows x 4 KiB in objects)",
      samples,
      nil,
      Map.merge(%{rows: row_count}, plan_info)
    )
  end

  defp bench_metadata_page(ws, row_count) do
    {_, captured} =
      Helpers.capture_sql_queries(fn ->
        _ = Objects.metadata_page(:workspace, ws, 0, 500)
      end)

    samples =
      for _ <- 1..25 do
        Helpers.time_ms(fn ->
          page = Objects.metadata_page(:workspace, ws, 0, 500)
          true = length(page) == 500
        end)
      end

    plan_info = Helpers.explain_objects_selects(captured)
    assert_index_plan!("server.pg_metadata_page_500", plan_info)

    Helpers.emit(
      "server.pg_metadata_page_500",
      "Objects.metadata_page/4 (ScopeStream catch-up page of 500)",
      samples,
      nil,
      Map.merge(%{rows: row_count}, plan_info)
    )
  end

  defp bench_memberships_list(account, seeded_acct, row_count, workspace_count) do
    {_, captured} =
      Helpers.capture_sql_queries(fn ->
        _ = Memberships.list(account)
      end)

    {_, seeded_queries} =
      Helpers.count_sql_queries(fn ->
        _ =
          from(o in "objects",
            where: o.scope_kind == "workspace" and o.object_type in [16, 32],
            where: fragment("? @> ?", o.account_ids, type(^[seeded_acct], {:array, :binary})),
            distinct: true,
            select: o.scope_id
          )
          |> Repo.all()
      end)

    {samples, total_queries} =
      Helpers.count_sql_queries(fn ->
        for _ <- 1..20 do
          Helpers.time_ms(fn ->
            _ = Memberships.list(account)
          end)
        end
      end)

    plan_info = Helpers.explain_objects_selects(captured)
    assert_index_plan!("server.pg_memberships_list", plan_info)

    Helpers.emit(
      "server.pg_memberships_list",
      "Memberships.list/1 across multi-workspace objects table",
      samples,
      nil,
      Map.merge(
        %{
          rows: row_count + workspace_count,
          sql_queries: Float.round(total_queries / 20, 2),
          seeded_candidate_queries: seeded_queries
        },
        plan_info
      )
    )
  end

  defp bench_workspace_principals(ws, seeded_acct, row_count) do
    {_, captured} =
      Helpers.capture_sql_queries(fn ->
        [^seeded_acct] = Objects.workspace_principals(ws)
      end)

    samples =
      for _ <- 1..25 do
        Helpers.time_ms(fn ->
          [^seeded_acct] = Objects.workspace_principals(ws)
        end)
      end

    plan_info = Helpers.explain_objects_selects(captured)
    assert_index_plan!("server.pg_workspace_principals", plan_info)

    Helpers.emit(
      "server.pg_workspace_principals",
      "Objects.workspace_principals/1 (WorkspaceChannel.join hot query)",
      samples,
      nil,
      Map.merge(%{rows: row_count}, plan_info)
    )
  end

  defp bench_resource_page_cold(ws, seeded_acct, target_res, row_count) do
    {_, captured} =
      Helpers.capture_sql_queries(fn ->
        {[{^row_count, _, 41, _}], true} = Objects.resource_page(ws, seeded_acct, target_res, 0)
      end)

    samples =
      for _ <- 1..25 do
        Helpers.time_ms(fn ->
          {[{^row_count, _, 41, _}], true} = Objects.resource_page(ws, seeded_acct, target_res, 0)
        end)
      end

    plan_info = Helpers.explain_objects_selects(captured)
    assert_index_plan!("server.pg_resource_page_cold", plan_info)

    Helpers.emit(
      "server.pg_resource_page_cold",
      "Objects.resource_page/4 cold fetch (cursor=0, 1 doc in N objects)",
      samples,
      nil,
      Map.merge(%{rows: row_count}, plan_info)
    )
  end

  defp bench_ephemeral_cleanup_scan(now, row_count, workspace_count) do
    {_, captured} =
      Helpers.capture_sql_queries(fn ->
        [_ | _] = Cleanup.expired_message_ids(now)
      end)

    samples =
      for _ <- 1..25 do
        Helpers.time_ms(fn ->
          ids = Cleanup.expired_message_ids(now)
          true = ids != []
        end)
      end

    plan_info = Helpers.explain_objects_selects(captured)
    assert_index_plan!("server.pg_ephemeral_cleanup_scan", plan_info)

    Helpers.emit(
      "server.pg_ephemeral_cleanup_scan",
      "Retention.Cleanup ephemeral message cutoff lookup across objects",
      samples,
      nil,
      Map.merge(%{rows: row_count + workspace_count}, plan_info)
    )
  end
end
