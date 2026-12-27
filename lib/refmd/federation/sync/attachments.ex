defmodule Refmd.Federation.Sync.Attachments do
  @moduledoc """
  Manifest-verified on-demand S2S attachment chunk fetching from participating
  peer servers.
  """

  alias Refmd.Federation.{Config, HttpClient}
  alias Refmd.Federation.Sync.Peers
  alias Refmd.Protocol
  alias Refmd.Sync.{Attachments, ObjectType, Objects, Quotas}

  require ObjectType

  @doc "Reads a local chunk or fetches it from a participating federated peer and caches it locally."
  @spec get_or_fetch_chunk(binary(), binary(), non_neg_integer()) ::
          {:ok, binary()} | {:error, atom()}
  def get_or_fetch_chunk(workspace, attachment, index) do
    case Attachments.get_chunk(workspace, attachment, index) do
      {:ok, data} -> {:ok, data}
      {:error, :not_found} -> fetch_remote_chunk(workspace, attachment, index)
      error -> error
    end
  end

  @doc """
  Fetches attachment chunk `index` from a participating peer after verifying all
  chunks against the stored attachment manifest before persisting to cache.
  """
  @spec fetch_remote_chunk(binary(), binary(), non_neg_integer()) ::
          {:ok, binary()} | {:error, :not_found}
  def fetch_remote_chunk(<<_::128>> = workspace, <<_::128>> = attachment, index)
      when is_integer(index) and index >= 0 do
    with true <- Config.enabled?(),
         {:ok,
          %{
            position: manifest_pos,
            type: manifest_type,
            bytes: manifest_bytes,
            chunk_count: count,
            origin: origin
          }} <- find_stored_manifest(workspace, attachment),
         true <- index < count and count > 0 and count <= Attachments.max_chunks(),
         peers = prioritized_peers(workspace, origin),
         true <- peers != [] do
      Enum.find_value(peers, {:error, :not_found}, fn peer ->
        with {:ok, chunks, total_bytes} <-
               download_all_chunks(peer, workspace, attachment, count),
             true <- verify_manifest_chunks(manifest_type, manifest_bytes, chunks),
             :ok <- Quotas.check(:workspace, workspace, total_bytes) do
          chunks
          |> Enum.with_index()
          |> Enum.each(fn {data, idx} ->
            _ = Attachments.cache_federated_chunk(workspace, attachment, idx, data, manifest_pos)
          end)

          {:ok, Enum.at(chunks, index)}
        else
          _ -> nil
        end
      end)
    else
      _ -> {:error, :not_found}
    end
  end

  defp find_stored_manifest(workspace, attachment) do
    workspace
    |> Objects.workspace_manifest_objects()
    |> Enum.find_value({:error, :not_found}, fn {pos, type, bytes, origin} ->
      check =
        if type == ObjectType.attachment_manifest_v2(),
          do: Protocol.attachment_manifest_v2_check(bytes, []),
          else: Protocol.attachment_manifest_check(bytes, [])

      case check do
        {:ok, ^attachment, _resource, count, _} ->
          {:ok, %{position: pos, type: type, bytes: bytes, chunk_count: count, origin: origin}}

        _ ->
          nil
      end
    end)
  end

  defp prioritized_peers(workspace, origin) do
    peers = Peers.list_peers(workspace)

    if is_binary(origin) and origin in peers do
      [origin | Enum.reject(peers, &(&1 == origin))]
    else
      peers
    end
  end

  defp download_all_chunks(peer, workspace, attachment, count) do
    ws_b64 = Base.url_encode64(workspace, padding: false)
    att_b64 = Base.url_encode64(attachment, padding: false)
    max_chunk = Attachments.max_chunk()
    max_total = Attachments.max_bytes() + count * 1024

    Enum.reduce_while(0..(count - 1), {:ok, [], 0}, fn idx, {:ok, acc, total} ->
      path = "/_refmd/federation/v1/workspaces/#{ws_b64}/attachments/#{att_b64}/chunks/#{idx}"

      case HttpClient.signed_request(:get, peer, path, nil,
             deadline_ms: 10_000,
             body_limit: max_chunk + 1024
           ) do
        {:ok, %{status: 200, body: data}}
        when is_binary(data) and byte_size(data) > 0 and byte_size(data) <= max_chunk ->
          next_total = total + byte_size(data)

          if next_total <= max_total and
               Quotas.check(:workspace, workspace, next_total) == :ok do
            {:cont, {:ok, [data | acc], next_total}}
          else
            {:halt, :error}
          end

        _ ->
          {:halt, :error}
      end
    end)
    |> case do
      {:ok, chunks, total} -> {:ok, Enum.reverse(chunks), total}
      :error -> :error
    end
  end

  defp verify_manifest_chunks(ObjectType.attachment_manifest_v2(), manifest_bytes, chunks) do
    match?({:ok, _, _, _, true}, Protocol.attachment_manifest_v2_check(manifest_bytes, chunks))
  end

  defp verify_manifest_chunks(ObjectType.attachment_manifest(), manifest_bytes, chunks) do
    match?({:ok, _, _, _, true}, Protocol.attachment_manifest_check(manifest_bytes, chunks))
  end
end
