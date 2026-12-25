defmodule Refmd.Perf.ServerBench.SyncBench do
  @moduledoc false
  # Server sync, storage, presence, federation, and ScopeServer contention benchmarks.

  import Ecto.Query

  alias Refmd.{Protocol, Repo}
  alias Refmd.Federation.Presence
  alias Refmd.Perf.ServerBench.Helpers
  alias Refmd.Sync.{Codec, ObjectType, Scopes, ScopeStore}

  require ObjectType

  @zero_hash :binary.copy(<<0>>, 48)
  @valid_kem_pk <<1::16, 1568::16, 0::size(1568)-unit(8)>>

  def run(workspace, account, scenario) do
    bench_attachment_chunk_put_get_1mib()
    bench_presence_non_federated(workspace)
    bench_s2s_federation_receive_presence(workspace)
    bench_scope_server_concurrent_views(workspace)
    bench_scope_server_rw_contention(workspace, account, scenario)
    bench_scope_server_cold_restore_20k()
  end

  defp bench_attachment_chunk_put_get_1mib do
    chunk = :crypto.strong_rand_bytes(1_048_576)
    key = "perf/bench-#{System.unique_integer([:positive])}/chunk-0"
    keys = [key | Enum.map(1..20, &"#{key}-#{&1}")]

    try do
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
    after
      Enum.each(keys, fn k -> _ = Refmd.Storage.delete(k) end)
    end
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

  defp bench_scope_server_cold_restore_20k do
    owner = build_v2_account()
    ws = :crypto.strong_rand_bytes(16)
    total_rows = 20_000
    checkpoint_pos = 19_500
    delta_rows = total_rows - checkpoint_pos
    checkpoint_rk_count = 2_000
    delta_rk_count = 50

    try do
      {:ok, _} = Scopes.submit(:account, owner.id, owner.initial_submission, owner.id)
      {create_sub, h0, wk0_id} = build_v2_create_workspace(ws, owner)
      {:ok, [1]} = Scopes.submit(:workspace, ws, create_sub, owner.id)

      all_rk =
        build_v2_resource_key_objects(
          ws,
          wk0_id,
          [h0],
          owner,
          checkpoint_rk_count + delta_rk_count
        )

      {prefix_rk, delta_rk} = Enum.split(all_rk, checkpoint_rk_count)

      prefix_rk
      |> Enum.chunk_every(500)
      |> Enum.each(fn batch ->
        objs = Enum.map(batch, fn {type, bytes, _res_id} -> {type, bytes} end)
        {:ok, _} = Scopes.submit(:workspace, ws, Codec.encode_submission(objs), owner.id)
      end)

      insert_v2_update_batches(
        ws,
        owner.device.certificate,
        1 + checkpoint_rk_count + 1,
        checkpoint_pos
      )

      from(s in "scopes", where: s.kind == "workspace" and s.scope_id == ^ws)
      |> Repo.update_all(set: [last_position: checkpoint_pos])

      {:ok, _} = Scopes.view(:workspace, ws)
      :ok = Scopes.stop(:workspace, ws)

      cp_19500 = ScopeStore.load_checkpoint(:workspace, ws)

      unless cp_19500 != nil and cp_19500.position == checkpoint_pos do
        raise "expected scope_checkpoints at #{checkpoint_pos}, got: #{inspect(cp_19500)}"
      end

      insert_raw_resource_keys(ws, delta_rk, checkpoint_pos + 1)

      insert_v2_update_batches(
        ws,
        owner.device.certificate,
        checkpoint_pos + delta_rk_count + 1,
        total_rows
      )

      from(s in "scopes", where: s.kind == "workspace" and s.scope_id == ^ws)
      |> Repo.update_all(set: [last_position: total_rows])

      Repo.query!("ANALYZE objects")

      rewind_checkpoint = fn ->
        :ok = Scopes.stop(:workspace, ws)

        from(c in "scope_checkpoints",
          where: c.scope_kind == "workspace" and c.scope_id == ^ws
        )
        |> Repo.update_all(
          set: [
            position: cp_19500.position,
            account_ids: cp_19500.account_ids,
            bytes: cp_19500.bytes
          ]
        )
      end

      for _ <- 1..2 do
        rewind_checkpoint.()
        {:ok, view} = Scopes.view(:workspace, ws)
        true = Protocol.federated_workspace_view_state(view).is_v2
        true = ScopeStore.load_checkpoint(:workspace, ws).position == total_rows
      end

      samples =
        for _ <- 1..12 do
          rewind_checkpoint.()

          Helpers.time_ms(fn ->
            {:ok, view} = Scopes.view(:workspace, ws)
            state = Protocol.federated_workspace_view_state(view)
            true = state.is_v2 and state.heads == [h0]
          end)
        end

      Helpers.emit(
        "server.scope_server_cold_restore_20k",
        "Cold ScopeServer wake (19,500 checkpoint + 500 delta = 20,000 objects)",
        samples,
        nil,
        %{
          rows: total_rows,
          checkpoint_position: checkpoint_pos,
          delta_rows: delta_rows,
          delta_state_rows: delta_rk_count
        }
      )
    after
      Scopes.stop(:workspace, ws)
      Scopes.stop(:account, owner.id)

      Repo.delete_all(from(o in "objects", where: o.scope_id in ^[ws, owner.id]))

      Repo.delete_all(from(s in "scopes", where: s.scope_id in ^[ws, owner.id]))
    end
  end

  defp insert_raw_resource_keys(ws, rk_entries, start_pos) do
    now = DateTime.utc_now()

    rows =
      rk_entries
      |> Enum.with_index(start_pos)
      |> Enum.map(fn {{type, bytes, res_id}, pos} ->
        %{
          scope_kind: "workspace",
          scope_id: ws,
          position: pos,
          object_type: type,
          bytes: bytes,
          digest: Codec.digest({type, bytes}),
          stored_at: now,
          resource_ids: [res_id],
          resource_id: nil,
          signer_certificate: nil,
          header_sequence: nil,
          account_ids: []
        }
      end)

    Repo.insert_all("objects", rows)
  end

  defp insert_v2_update_batches(ws, signer_cert, from_pos, to_pos) when from_pos <= to_pos do
    now = DateTime.utc_now()
    payload = :binary.copy(<<0x5A, 0xA5, 0xC3, 0x3C>>, 256)

    from_pos..to_pos
    |> Stream.chunk_every(1_000)
    |> Enum.each(fn chunk ->
      rows =
        Enum.map(chunk, fn pos ->
          res_idx = rem(pos, 2_000) + 1
          res_id = <<res_idx::64, 0xA1B2C3D4E5F60718::64>>

          %{
            scope_kind: "workspace",
            scope_id: ws,
            position: pos,
            object_type: ObjectType.update_batch_v2(),
            bytes: payload,
            digest: :crypto.hash(:sha384, <<ws::binary, pos::64>>),
            stored_at: now,
            resource_ids: [res_id],
            resource_id: res_id,
            signer_certificate: signer_cert,
            header_sequence: pos,
            account_ids: []
          }
        end)

      Repo.insert_all("objects", rows)
    end)
  end

  defp labeled_hash(label, context) do
    labeled = <<
      byte_size(label)::8,
      label::binary,
      byte_size(context)::32,
      context::binary
    >>

    :crypto.hash(:sha384, labeled)
  end

  defp sign_one!(seed, label, tbs) do
    {:ok, [sig]} = Protocol.mldsa87_sign_batch(seed, label, [tbs])
    <<tbs::binary, sig::binary>>
  end

  defp dummy_aead_ciphertext(sender_cert) do
    <<
      1::16,
      sender_cert::binary-size(48),
      0::32,
      12::8,
      0::96,
      16::32,
      0::128
    >>
  end

  defp encode_hash_vec(hashes) do
    sorted = hashes |> Enum.uniq() |> Enum.sort()
    body = IO.iodata_to_binary(sorted)
    <<byte_size(body)::16, body::binary>>
  end

  defp build_v2_account do
    account_id = :crypto.strong_rand_bytes(16)
    {:ok, id_seed, id_pk} = Protocol.s2s_generate_signing_key()
    {:ok, cert_seed, cert_pk} = Protocol.s2s_generate_signing_key()
    fingerprint = labeled_hash("refmd.v1.account-fingerprint", id_pk)

    auth_tbs = <<
      1::16,
      account_id::binary-size(16),
      0::64,
      @zero_hash::binary,
      1_000::64,
      1::16,
      0::32,
      id_pk::binary,
      cert_pk::binary
    >>

    auth_rec = sign_one!(id_seed, "refmd.v1.authority-record", auth_tbs)
    h0 = labeled_hash("refmd.v1.account-record-hash", auth_rec)

    dev_id = :crypto.strong_rand_bytes(16)
    {:ok, dev_seed, dev_pk} = Protocol.s2s_generate_signing_key()

    dev_tbs = <<
      1::16,
      account_id::binary-size(16),
      1::64,
      h0::binary-size(48),
      1_001::64,
      2::16,
      dev_id::binary-size(16),
      dev_pk::binary,
      @valid_kem_pk::binary,
      1::16,
      0::8
    >>

    dev_rec = sign_one!(cert_seed, "refmd.v1.device-certificate", dev_tbs)
    dev_hash = labeled_hash("refmd.v1.account-record-hash", dev_rec)
    dev = %{id: dev_id, seed: dev_seed, pk: dev_pk, certificate: dev_hash}

    submission =
      Codec.encode_submission([
        {ObjectType.account_record(), auth_rec},
        {ObjectType.account_record(), dev_rec}
      ])

    %{
      id: account_id,
      fingerprint: fingerprint,
      sequence: 1,
      device: dev,
      initial_submission: submission
    }
  end

  defp build_v2_create_workspace(ws, owner) do
    owner_dev = owner.device
    wk0 = :binary.copy(<<0x42>>, 32)

    wk_id_input = <<
      ws::binary-size(16),
      0::16,
      0::16,
      owner_dev.certificate::binary-size(48),
      wk0::binary-size(32)
    >>

    wk0_id = labeled_hash("refmd.v2.workspace-key-id", wk_id_input)

    private_settings =
      <<wk0_id::binary-size(48), dummy_aead_ciphertext(owner_dev.certificate)::binary>>

    tbs = <<
      2::16,
      ws::binary-size(16),
      0::16,
      0::16,
      1_000::64,
      owner.id::binary-size(16),
      owner_dev.certificate::binary-size(48),
      owner.sequence::64,
      1::16,
      owner.fingerprint::binary-size(48),
      0::16,
      30::32,
      90::32,
      private_settings::binary,
      wk0_id::binary-size(48)
    >>

    entry = sign_one!(owner_dev.seed, "refmd.v2.authorization-entry", tbs)
    entry_hash = labeled_hash("refmd.v2.authorization-entry-hash", entry)
    sub = Codec.encode_submission([{ObjectType.authorization_entry_v2(), entry}])
    {sub, entry_hash, wk0_id}
  end

  defp build_v2_resource_key_objects(ws, wk_id, auth_heads, author, count) do
    author_dev = author.device

    signer_v2 = <<
      author_dev.certificate::binary-size(48),
      author.sequence::64,
      encode_hash_vec(auth_heads)::binary
    >>

    wrapped_ct = dummy_aead_ciphertext(author_dev.certificate)

    items_and_tbs =
      for idx <- 1..count do
        resource_id = <<idx::64, 0xA1B2C3D4E5F60718::64>>
        rk_secret = :crypto.hash(:sha256, <<0x55::8, idx::64>>)

        rk_id_input = <<
          ws::binary-size(16),
          resource_id::binary-size(16),
          wk_id::binary-size(48),
          0::16,
          author_dev.certificate::binary-size(48),
          rk_secret::binary-size(32)
        >>

        key_id = labeled_hash("refmd.v2.resource-key-id", rk_id_input)

        encoded_item = <<
          resource_id::binary-size(16),
          key_id::binary-size(48),
          0::16,
          wrapped_ct::binary,
          0::16
        >>

        leaf = labeled_hash("refmd.v2.resource-key-leaf", encoded_item)

        batch_tbs = <<
          ws::binary-size(16),
          wk_id::binary-size(48),
          signer_v2::binary,
          1::32,
          leaf::binary-size(48)
        >>

        {resource_id, encoded_item, batch_tbs}
      end

    tbs_list = Enum.map(items_and_tbs, &elem(&1, 2))
    {:ok, sigs} = Protocol.mldsa87_sign_batch(author_dev.seed, "refmd.v2.resource-key", tbs_list)

    Enum.zip(items_and_tbs, sigs)
    |> Enum.map(fn {{resource_id, encoded_item, batch_tbs}, sig} ->
      bytes = <<
        batch_tbs::binary,
        sig::binary,
        byte_size(encoded_item)::32,
        encoded_item::binary
      >>

      {ObjectType.resource_keys_v2(), bytes, resource_id}
    end)
  end
end
