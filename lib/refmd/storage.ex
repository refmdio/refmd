defmodule Refmd.Storage do
  @moduledoc """
  Object storage for attachment chunks: S3-compatible storage, or the local
  file system for single-node deployments (technology, section 2). Keys are
  paths of base64url segments; values are ciphertexts.
  """

  @callback put(key :: String.t(), data :: binary()) :: :ok | {:error, term()}
  @callback get(key :: String.t()) :: {:ok, binary()} | {:error, :not_found | term()}
  @callback delete(key :: String.t()) :: :ok | {:error, term()}

  defp adapter, do: Application.fetch_env!(:refmd, __MODULE__)[:adapter]

  def put(key, data), do: adapter().put(key, data)
  def get(key), do: adapter().get(key)
  def delete(key), do: adapter().delete(key)

  @doc "The key of an attachment chunk."
  def chunk_key(workspace, attachment, index) do
    Enum.join(
      [encode(workspace), "attachments", encode(attachment), Integer.to_string(index)],
      "/"
    )
  end

  defp encode(id), do: Base.url_encode64(id, padding: false)
end
