defmodule Refmd.Sync.Attachments do
  @moduledoc """
  Upload, download, and manifest checks of attachment chunks
  (`docs/sync.md`, section 12).
  """

  import Ecto.Query

  alias Refmd.{Protocol, Repo, Storage}
  alias Refmd.Sync.ObjectType

  require ObjectType

  # The encoding of a chunk's AeadCiphertext: 1 MiB of plaintext and the
  # fields around it.
  @max_chunk 1024 * 1024 + 1024

  def max_chunk, do: @max_chunk

  # One attachment defaults to at most 100 MiB (docs/sync.md, section 13),
  # configurable via `config :refmd, Refmd.Sync.Attachments, max_bytes: n`
  # (env: `REFMD_MAX_ATTACHMENT_MB`).
  @default_max_bytes 100 * 1024 * 1024
  @chunk_plaintext_bytes 1024 * 1024

  @doc "Maximum single attachment size in bytes (at least 1 MiB)."
  @spec max_bytes() :: pos_integer()
  def max_bytes do
    case Application.get_env(:refmd, __MODULE__, [])[:max_bytes] do
      value when is_integer(value) and value >= @chunk_plaintext_bytes -> value
      _ -> @default_max_bytes
    end
  end

  @doc "Maximum chunk count allowed for a single attachment."
  @spec max_chunks() :: pos_integer()
  def max_chunks do
    div(max_bytes() + @chunk_plaintext_bytes - 1, @chunk_plaintext_bytes)
  end

  @doc """
  Stores an uploaded chunk. A chunk is written once: only the account that
  uploaded it may upload it again, with the same bytes, until a manifest
  refers to it; nobody may change it afterwards.
  """
  def put_chunk(workspace, attachment, index, data, uploader)
      when byte_size(data) <= @max_chunk and is_integer(index) and index >= 0 do
    if index >= max_chunks() do
      {:error, :too_large}
    else
      digest = :crypto.hash(:sha384, data)

      with :ok <- Refmd.Sync.Quotas.check(:workspace, workspace, byte_size(data)),
           :ok <- claim(workspace, attachment, index, digest, uploader, byte_size(data)) do
        case Storage.put(Storage.chunk_key(workspace, attachment, index), data) do
          :ok ->
            :ok

          {:error, _} = err ->
            release_unreferenced_claim(workspace, attachment, index, digest, uploader)
            err
        end
      end
    end
  end

  def put_chunk(_workspace, _attachment, _index, _data, _uploader), do: {:error, :too_large}

  defp release_unreferenced_claim(workspace, attachment, index, digest, uploader) do
    from(c in "attachment_chunks",
      where:
        c.workspace == ^workspace and c.attachment == ^attachment and c.index == ^index and
          c.digest == ^digest and c.uploader == ^uploader and is_nil(c.manifest_position)
    )
    |> Repo.delete_all()
  end

  # Records the chunk before its bytes are written, so that two uploads of
  # different bytes cannot both succeed.
  defp claim(workspace, attachment, index, digest, uploader, size) do
    %{rows: rows} =
      Repo.query!(
        """
        INSERT INTO attachment_chunks (id, workspace, attachment, index, size, digest, uploader, uploaded_at)
        VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, $6, now() AT TIME ZONE 'utc')
        ON CONFLICT (workspace, attachment, index) DO UPDATE SET uploaded_at = excluded.uploaded_at
        WHERE attachment_chunks.manifest_position IS NULL
          AND attachment_chunks.uploader = excluded.uploader
          AND attachment_chunks.digest = excluded.digest
        RETURNING id
        """,
        [workspace, attachment, index, size, digest, uploader]
      )

    if rows == [], do: {:error, :forbidden}, else: :ok
  end

  @doc "Reads a stored chunk from local storage."
  def get_chunk(workspace, attachment, index) do
    Storage.get(Storage.chunk_key(workspace, attachment, index))
  end

  @doc "Caches a manifest-verified chunk fetched from a participating federated peer."
  def cache_federated_chunk(workspace, attachment, index, data, manifest_position)
      when byte_size(data) <= @max_chunk and is_integer(index) and index >= 0 and
             is_integer(manifest_position) and manifest_position > 0 do
    digest = :crypto.hash(:sha384, data)
    uploader = <<0::128>>

    %{rows: rows} =
      Repo.query!(
        """
        INSERT INTO attachment_chunks (id, workspace, attachment, index, size, digest, uploader, uploaded_at, manifest_position)
        VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, $6, now() AT TIME ZONE 'utc', $7)
        ON CONFLICT (workspace, attachment, index) DO NOTHING
        RETURNING id
        """,
        [workspace, attachment, index, byte_size(data), digest, uploader, manifest_position]
      )

    if rows != [] do
      Storage.put(Storage.chunk_key(workspace, attachment, index), data)
    else
      :ok
    end
  end

  def cache_federated_chunk(_, _, _, _, _), do: {:error, :too_large}

  @doc """
  Whether a guest with `covered_resources` (and certificate hash `certificate`)
  may read chunks of `attachment`: either the attachment's manifest belongs to
  one of `covered_resources`, or the guest uploaded the chunk itself.
  """
  def guest_may_read?(workspace, covered_resources, certificate, attachment) do
    resources = MapSet.to_list(covered_resources)

    referenced? =
      resources != [] and
        (from(c in "attachment_chunks",
           join: o in "objects",
           on:
             o.scope_kind == "workspace" and o.scope_id == c.workspace and
               o.position == c.manifest_position,
           where:
             c.workspace == ^workspace and c.attachment == ^attachment and
               not is_nil(c.manifest_position) and
               o.resource_id in ^resources
         )
         |> Repo.exists?() or manifest_referenced?(workspace, resources, attachment))

    referenced? or
      from(c in "attachment_chunks",
        where:
          c.workspace == ^workspace and c.attachment == ^attachment and
            c.uploader == ^certificate
      )
      |> Repo.exists?()
  end

  defp manifest_referenced?(workspace, resources, attachment) do
    manifest_types = [ObjectType.attachment_manifest(), ObjectType.attachment_manifest_v2()]

    from(o in "objects",
      where:
        o.scope_kind == "workspace" and o.scope_id == ^workspace and
          o.object_type in ^manifest_types and is_nil(o.deleted_at) and
          o.resource_id in ^resources,
      select: {o.object_type, o.bytes}
    )
    |> Repo.all()
    |> Enum.any?(fn {type, bytes} ->
      check =
        if type == ObjectType.attachment_manifest_v2(),
          do: Protocol.attachment_manifest_v2_check(bytes, []),
          else: Protocol.attachment_manifest_check(bytes, [])

      match?({:ok, ^attachment, _resource, _count, _}, check)
    end)
  end

  @doc "Metadata-only chunk-count bound check for S2S-originated v1 manifests."
  @spec check_manifest_bounds(binary()) :: :ok | :too_large
  def check_manifest_bounds(manifest),
    do: do_check_manifest_bounds(manifest, &Protocol.attachment_manifest_check/2)

  @doc "Metadata-only chunk-count bound check for S2S-originated v2 manifests."
  @spec check_manifest_v2_bounds(binary()) :: :ok | :too_large
  def check_manifest_v2_bounds(manifest),
    do: do_check_manifest_bounds(manifest, &Protocol.attachment_manifest_v2_check/2)

  defp do_check_manifest_bounds(manifest, checker) do
    limit = max_chunks()

    case checker.(manifest, []) do
      {:ok, _attachment, _resource, count, _} when count > 0 and count <= limit -> :ok
      {:ok, _attachment, _resource, _count, _} -> :too_large
      _ -> :ok
    end
  end

  @doc """
  Checks a submitted v1 manifest against the uploaded chunks: it is admitted only
  if the server holds `chunk_count` chunks whose hash is the manifest's.
  """
  @spec check_manifest(binary(), binary()) :: :ok | :pending | :too_large
  def check_manifest(workspace, manifest),
    do: do_check_manifest(workspace, manifest, &Protocol.attachment_manifest_check/2)

  @doc "Checks a submitted v2 `AttachmentManifestV2` against the uploaded chunks."
  @spec check_manifest_v2(binary(), binary()) :: :ok | :pending | :too_large
  def check_manifest_v2(workspace, manifest),
    do: do_check_manifest(workspace, manifest, &Protocol.attachment_manifest_v2_check/2)

  defp do_check_manifest(workspace, manifest, checker) do
    with {:ok, attachment, _resource, count, _} <- checker.(manifest, []),
         :ok <- if(count <= max_chunks(), do: :ok, else: :too_large),
         true <- all_chunks_recorded?(workspace, attachment, count),
         {:ok, chunks} <- read_chunks(workspace, attachment, count),
         {:ok, _, _, _, true} <- checker.(manifest, chunks) do
      :ok
    else
      :too_large -> :too_large
      _ -> :pending
    end
  end

  defp all_chunks_recorded?(workspace, attachment, count) when count > 0 do
    recorded =
      from(c in "attachment_chunks",
        where:
          c.workspace == ^workspace and c.attachment == ^attachment and c.index >= 0 and
            c.index < ^count,
        select: count()
      )
      |> Repo.one()

    recorded == count
  end

  defp all_chunks_recorded?(_workspace, _attachment, _count), do: false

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
