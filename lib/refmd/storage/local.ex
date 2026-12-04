defmodule Refmd.Storage.Local do
  @moduledoc """
  Stores objects as files under the configured root directory, writing each
  file atomically.
  """

  @behaviour Refmd.Storage

  defp root, do: Application.fetch_env!(:refmd, Refmd.Storage)[:root]

  defp path(key), do: Path.join(root(), key)

  @impl true
  def put(key, data) do
    path = path(key)
    temporary = path <> ".tmp"

    with :ok <- File.mkdir_p(Path.dirname(path)),
         :ok <- File.write(temporary, data, [:binary, :sync]) do
      File.rename(temporary, path)
    end
  end

  @impl true
  def get(key) do
    case File.read(path(key)) do
      {:ok, data} -> {:ok, data}
      {:error, :enoent} -> {:error, :not_found}
      error -> error
    end
  end

  @impl true
  def delete(key) do
    case File.rm(path(key)) do
      {:error, :enoent} -> :ok
      result -> result
    end
  end
end
