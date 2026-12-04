defmodule Refmd.Sync.Attachments do
  @moduledoc """
  Upload, download, and manifest checks of attachment chunks
  (`docs/sync.md`, section 12).
  """

  import Ecto.Query

  alias Refmd.{Protocol, Repo, Storage}

  # The encoding of a chunk's AeadCiphertext: 1 MiB of plaintext and the
  # fields around it.
  @max_chunk 1024 * 1024 + 1024

  def max_chunk, do: @max_chunk

  @doc "Stores an uploaded chunk."
  def put_chunk(workspace, attachment, index, data) when byte_size(data) <= @max_chunk do
    with :ok <- Refmd.Sync.Quotas.check(:workspace, workspace, byte_size(data)),
         :ok <- Storage.put(Storage.chunk_key(workspace, attachment, index), data) do
      Refmd.Sync.AttachmentChunk
      |> Ash.Changeset.for_create(:upload, %{
        workspace: workspace,
        attachment: attachment,
        index: index,
        size: byte_size(data)
      })
      |> Ash.create(authorize?: false)
      |> case do
        {:ok, _} -> :ok
        error -> error
      end
    end
  end

  def put_chunk(_workspace, _attachment, _index, _data), do: {:error, :too_large}

  @doc "Reads a stored chunk."
  def get_chunk(workspace, attachment, index) do
    Storage.get(Storage.chunk_key(workspace, attachment, index))
  end

  @doc """
  Checks a submitted manifest against the uploaded chunks: it is admitted only
  if the server holds `chunk_count` chunks whose hash is the manifest's.
  """
  @spec check_manifest(binary(), binary()) :: :ok | :pending
  def check_manifest(workspace, manifest) do
    with {:ok, attachment, _resource, count, _} <-
           Protocol.attachment_manifest_check(manifest, []),
         {:ok, chunks} <- read_chunks(workspace, attachment, count),
         {:ok, _, _, _, true} <- Protocol.attachment_manifest_check(manifest, chunks) do
      :ok
    else
      _ -> :pending
    end
  end

  defp read_chunks(workspace, attachment, count) do
    Enum.reduce_while(0..(count - 1)//1, {:ok, []}, fn index, {:ok, acc} ->
      case get_chunk(workspace, attachment, index) do
        {:ok, data} -> {:cont, {:ok, [data | acc]}}
        _ -> {:halt, :missing}
      end
    end)
    |> case do
      {:ok, chunks} -> {:ok, Enum.reverse(chunks)}
      other -> other
    end
  end

  @doc "Records that a stored manifest refers to the chunks of an attachment."
  def mark_referenced(workspace, attachment, position) do
    from(c in "attachment_chunks",
      where: c.workspace == ^workspace and c.attachment == ^attachment
    )
    |> Repo.update_all(set: [manifest_position: position])
  end
end
