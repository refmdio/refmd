defmodule Refmd.Federation.ServerKeyStore.Remote do
  @moduledoc false

  import Ecto.Query

  alias Refmd.Federation.{HttpClient, ServerKeyStore}
  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.Objects

  @cooldown_table :refmd_federation_cooldowns
  @max_cached_keys 4_096
  @refresh_cooldown_ms 60_000

  def fetch_remote_key(server_name, key_id) do
    server = String.downcase(String.trim(server_name))
    now_ms = Refmd.Clock.now_ms()

    case lookup_cached_remote_key(server, key_id, now_ms) do
      {:ok, pk} ->
        {:ok, pk}

      :miss ->
        refresh_remote_keys(server, key_id, now_ms)
    end
  end

  def ingest_remote_document(server_name, doc_bytes) do
    server = String.downcase(String.trim(server_name))
    now_ms = Refmd.Clock.now_ms()
    pinned = latest_pinned_key(server)

    case Protocol.server_key_document_verify(doc_bytes, server, now_ms, pinned) do
      {:ok, verified} ->
        persist_remote_keys(server, verified, doc_bytes, now_ms)
        {:ok, verified}

      {:error, _} = err ->
        err
    end
  end

  defp lookup_cached_remote_key(server, key_id, now_ms) do
    case :ets.lookup(ServerKeyStore.ets_table(), {:remote, server, key_id}) do
      [{_, %{public_key: pk, valid_until_ms: valid_until, expired_at_ms: expired_at}}] ->
        if key_usable_at?(valid_until, expired_at, now_ms), do: {:ok, pk}, else: :miss

      _ ->
        row =
          from(k in "federation_server_keys",
            where: k.server_name == ^server and k.key_id == ^key_id,
            select: %{
              public_key: k.public_key,
              valid_until: k.valid_until,
              expired_at: k.expired_at
            }
          )
          |> Repo.one()

        case row do
          %{public_key: pk, valid_until: valid_until, expired_at: expired_at} ->
            valid_ms = Objects.to_unix_ms(valid_until)
            exp_ms = expired_at && Objects.to_unix_ms(expired_at)

            if key_usable_at?(valid_ms, exp_ms, now_ms) do
              put_remote_cache(server, key_id, pk, valid_ms, exp_ms)
              {:ok, pk}
            else
              :miss
            end

          nil ->
            :miss
        end
    end
  end

  defp key_usable_at?(valid_until_ms, nil, now_ms), do: valid_until_ms > now_ms

  defp key_usable_at?(valid_until_ms, expired_at_ms, now_ms),
    do: valid_until_ms > now_ms and expired_at_ms > now_ms

  defp refresh_remote_keys(server, wanted_key_id, now_ms) do
    # Per-domain cooldown prevents random-key_id reflection DoS against outbound HTTP.
    case :ets.lookup(@cooldown_table, {:key_refresh, server}) do
      [{_, until_ms}] when until_ms > now_ms ->
        {:error, :unknown_key_id}

      _ ->
        Refmd.Federation.State.put_cooldown(
          {:key_refresh, server},
          now_ms + @refresh_cooldown_ms,
          now_ms
        )

        with {:ok, %{status: 200, body: body}} <-
               HttpClient.unsigned_get(server, "/_refmd/key/v1/server",
                 deadline_ms: 4_000,
                 body_limit: 256 * 1024
               ),
             {:ok, doc_bytes} <- extract_key_document_bytes(body),
             {:ok, _verified} <- ingest_remote_document(server, doc_bytes),
             {:ok, pk} <- lookup_cached_remote_key(server, wanted_key_id, now_ms) do
          {:ok, pk}
        else
          {:ok, %{status: status}} -> {:error, {:key_fetch_failed, status}}
          {:error, reason} -> {:error, reason}
          :miss -> {:error, :unknown_key_id}
        end
    end
  end

  defp extract_key_document_bytes(body) when is_binary(body) do
    case JSON.decode(body) do
      {:ok, %{"document" => b64}} when is_binary(b64) ->
        case Base.decode64(b64) do
          {:ok, raw} -> {:ok, raw}
          :error -> {:error, :invalid_key_document}
        end

      _ ->
        {:error, :invalid_key_document}
    end
  end

  defp latest_pinned_key(server) do
    row =
      from(k in "federation_server_keys",
        where: k.server_name == ^server and is_nil(k.expired_at),
        order_by: [desc: k.pinned_at, desc: k.updated_at],
        limit: 1,
        select: {k.key_id, k.public_key}
      )
      |> Repo.one()

    case row do
      {key_id, pk} -> {key_id, pk}
      nil -> nil
    end
  end

  defp persist_remote_keys(server, verified, raw_doc, now_ms) do
    now_dt = DateTime.from_unix!(now_ms, :millisecond)
    valid_until_ms = verified.valid_until_ts
    valid_until_dt = DateTime.from_unix!(valid_until_ms, :millisecond)
    active_ids = Enum.map(verified.verify_keys, &elem(&1, 0))

    active_rows =
      Enum.map(verified.verify_keys, fn {key_id, pk} ->
        put_remote_cache(server, key_id, pk, valid_until_ms, nil)

        %{
          server_name: server,
          key_id: key_id,
          public_key: pk,
          valid_until: valid_until_dt,
          expired_at: nil,
          raw_document: raw_doc,
          pinned_at: now_dt,
          inserted_at: now_dt,
          updated_at: now_dt
        }
      end)

    old_rows =
      Enum.map(verified.old_verify_keys, fn {key_id, pk, expired_ts} ->
        clamped_exp = min(expired_ts, valid_until_ms)
        exp_dt = DateTime.from_unix!(clamped_exp, :millisecond)
        put_remote_cache(server, key_id, pk, valid_until_ms, clamped_exp)

        %{
          server_name: server,
          key_id: key_id,
          public_key: pk,
          valid_until: valid_until_dt,
          expired_at: exp_dt,
          raw_document: raw_doc,
          pinned_at: now_dt,
          inserted_at: now_dt,
          updated_at: now_dt
        }
      end)

    Repo.transaction(fn ->
      # Expire previously active keys omitted from the rotated document so
      # `latest_pinned_key` advances deterministically to the newly active key.
      from(k in "federation_server_keys",
        where:
          k.server_name == ^server and is_nil(k.expired_at) and
            k.key_id not in ^active_ids
      )
      |> Repo.update_all(set: [expired_at: now_dt, updated_at: now_dt])

      rows = active_rows ++ old_rows

      if rows != [] do
        Repo.insert_all("federation_server_keys", rows,
          on_conflict:
            {:replace,
             [:public_key, :valid_until, :expired_at, :raw_document, :pinned_at, :updated_at]},
          conflict_target: [:server_name, :key_id]
        )
      end
    end)

    :ok
  end

  defp put_remote_cache(server, key_id, pk, valid_ms, exp_ms) do
    if :ets.info(ServerKeyStore.ets_table(), :size) >= @max_cached_keys do
      :ets.select_delete(ServerKeyStore.ets_table(), [{{{:remote, :_, :_}, :_}, [], [true]}])
    end

    :ets.insert(
      ServerKeyStore.ets_table(),
      {{:remote, server, key_id},
       %{public_key: pk, valid_until_ms: valid_ms, expired_at_ms: exp_ms}}
    )
  end
end
