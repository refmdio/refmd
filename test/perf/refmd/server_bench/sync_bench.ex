defmodule Refmd.Perf.ServerBench.SyncBench do
  @moduledoc false
  # Server sync, storage, presence, federation, and ScopeServer contention benchmarks.

  import Ecto.Query

  alias Refmd.{Protocol, Repo}
  alias Refmd.Federation.Presence
  alias Refmd.Perf.ServerBench.Helpers
  alias Refmd.Sync.Scopes

  def run(workspace, account, scenario) do
    bench_attachment_chunk_put_get_1mib()
    bench_presence_non_federated(workspace)
    bench_s2s_federation_receive_presence(workspace)
    bench_scope_server_concurrent_views(workspace)
    bench_scope_server_rw_contention(workspace, account, scenario)
  end

  defp bench_attachment_chunk_put_get_1mib do
    chunk = :crypto.strong_rand_bytes(1_048_576)
    key = "perf/bench-#{System.unique_integer([:positive])}/chunk-0"

    for _ <- 1..2 do
      :ok = Refmd.Storage.put(key, chunk)
      {:ok, ^chunk} = Refmd.Storage.get(key)
    end

    samples =
      for i <- 1..20 do
        k = "#{key}-#{i}"

        Helpers.time_ms(fn ->
          :ok = Refmd.Storage.put(k, chunk)
          {:ok, got} = Refmd.Storage.get(k)
          true = byte_size(got) == 1_048_576
        end)
      end

    Helpers.emit(
      "server.attachment_chunk_put_get_1mib",
      "Refmd.Storage PUT + GET roundtrip (1 MiB attachment chunk)",
      samples,
      nil,
      %{bytes: 1_048_576}
    )
  end

  defp bench_presence_non_federated(workspace) do
    resource = :crypto.strong_rand_bytes(16)
    payload = :crypto.strong_rand_bytes(96)
    for _ <- 1..3, do: :ok = Presence.relay_outbound(workspace, resource, payload)

    {samples, queries} =
      Helpers.count_sql_queries(fn ->
        for _ <- 1..100 do
          Helpers.time_ms(fn ->
            :ok = Presence.relay_outbound(workspace, resource, payload)
          end)
        end
      end)

    Helpers.emit(
      "server.presence_non_federated",
      "Presence.relay_outbound (non-federated workspace, warmed)",
      samples,
      nil,
      %{sql_queries: queries}
    )
  end

  defp bench_s2s_federation_receive_presence(workspace) do
    {:ok, seed, pk} = Protocol.s2s_generate_signing_key()
    ws_b64 = Base.url_encode64(workspace, padding: false)
    res_b64 = Base.url_encode64(:crypto.strong_rand_bytes(16), padding: false)
    msg_b64 = Base.encode64(:crypto.strong_rand_bytes(96))
    params = %{"workspace" => ws_b64, "resource" => res_b64, "message" => msg_b64}
    body = JSON.encode!(params)
    now_ms = System.system_time(:millisecond)
    nonce = :crypto.strong_rand_bytes(16)

    {:ok, sig} =
      Protocol.s2s_sign_request(
        seed,
        "mldsa87:1",
        "peer.example",
        "perf.local",
        "PUT",
        "/_refmd/federation/v1/presence",
        now_ms,
        nonce,
        body
      )

    for _ <- 1..3 do
      :ok =
        Protocol.s2s_verify_request(
          pk,
          "mldsa87:1",
          "peer.example",
          "perf.local",
          "PUT",
          "/_refmd/federation/v1/presence",
          now_ms,
          nonce,
          body,
          sig
        )

      _ = Presence.receive_presence("peer.example", params)
    end

    samples =
      for _ <- 1..30 do
        Helpers.time_ms(fn ->
          :ok =
            Protocol.s2s_verify_request(
              pk,
              "mldsa87:1",
              "peer.example",
              "perf.local",
              "PUT",
              "/_refmd/federation/v1/presence",
              now_ms,
              nonce,
              body,
              sig
            )

          _ = Presence.receive_presence("peer.example", params)
        end)
      end

    Helpers.emit(
      "server.s2s_federation_receive_presence",
      "S2S Federation ML-DSA-87 verify + Presence.receive_presence/2",
      samples,
      nil,
      %{bytes: byte_size(body)}
    )
  end

  defp bench_scope_server_concurrent_views(workspace) do
    {:ok, _} = Scopes.view(:workspace, workspace)

    for _ <- 1..2 do
      1..40
      |> Enum.map(fn _ -> Task.async(fn -> {:ok, _} = Scopes.view(:workspace, workspace) end) end)
      |> Task.await_many(15_000)
    end

    {samples, queries} =
      Helpers.count_sql_queries(fn ->
        for _ <- 1..20 do
          Helpers.time_ms(fn ->
            1..40
            |> Enum.map(fn _ ->
              Task.async(fn ->
                {:ok, view} = Scopes.view(:workspace, workspace)
                _ = Protocol.federated_workspace_view_state(view)
              end)
            end)
            |> Task.await_many(15_000)
          end)
        end
      end)

    Helpers.emit(
      "server.scope_server_40_concurrent_views",
      "40 concurrent Scopes.view(:workspace, ws) calls",
      samples,
      nil,
      %{sql_queries: queries, concurrency: 40}
    )
  end

  defp bench_scope_server_rw_contention(workspace, owner, scenario) do
    ws_steps =
      scenario["steps"]
      |> Enum.filter(&(&1["scope"] == "workspace" and &1["expect"] == "ok"))

    [_first_ws | tail_ws] = ws_steps
    tail_subs = Enum.map(tail_ws, &Base.decode64!(&1["submission"]))

    {samples, total_writes} =
      Enum.reduce(1..8, {[], 0}, fn _wave, {s_acc, w_acc} ->
        Repo.delete_all(
          from(o in "objects",
            where: o.scope_kind == "workspace" and o.scope_id == ^workspace and o.position > 1
          )
        )

        Repo.update_all(
          from(s in "scopes", where: s.kind == "workspace" and s.scope_id == ^workspace),
          set: [last_position: 1]
        )

        for {_, pid, _, _} <- DynamicSupervisor.which_children(Refmd.Sync.ScopeSupervisor) do
          DynamicSupervisor.terminate_child(Refmd.Sync.ScopeSupervisor, pid)
        end

        before_rows =
          Repo.one!(
            from(o in "objects",
              where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
              select: count(o.position)
            )
          )

        writer =
          Task.async(fn ->
            Enum.reduce(tail_subs, 0, fn sub, committed ->
              {:ok, positions} = Scopes.submit(:workspace, workspace, sub, owner)
              committed + length(positions)
            end)
          end)

        wave_samples =
          for _ <- 1..5 do
            Helpers.time_ms(fn ->
              {:ok, view} = Scopes.view(:workspace, workspace)
              _ = Protocol.federated_workspace_view_state(view)
            end)
          end

        committed = Task.await(writer, 15_000)

        after_rows =
          Repo.one!(
            from(o in "objects",
              where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
              select: count(o.position)
            )
          )

        unless committed > 0 and after_rows > before_rows do
          raise "bench_scope_server_rw_contention committed 0 writes (before=#{before_rows}, after=#{after_rows})"
        end

        {s_acc ++ wave_samples, w_acc + (after_rows - before_rows)}
      end)

    Helpers.emit(
      "server.scope_server_view_under_write_load",
      "Scopes.view(:workspace) latency under real concurrent DB writes",
      samples,
      nil,
      %{writers: 1, writes_committed: total_writes}
    )
  end
end
