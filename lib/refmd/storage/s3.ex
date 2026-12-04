defmodule Refmd.Storage.S3 do
  @moduledoc """
  Stores objects in an S3-compatible bucket, with requests signed by AWS
  Signature Version 4 through Req.

  Configuration: `:endpoint` (for example `https://s3.eu-central-1.amazonaws.com`
  or the URL of another provider), `:bucket`, `:region`, `:access_key_id`,
  `:secret_access_key`, and an optional `:prefix`.
  """

  @behaviour Refmd.Storage

  defp config, do: Application.fetch_env!(:refmd, Refmd.Storage)

  defp request(method, key, options \\ []) do
    config = config()

    path =
      Enum.join([config[:bucket], config[:prefix], key] |> Enum.reject(&(&1 in [nil, ""])), "/")

    Req.new(
      method: method,
      url: String.trim_trailing(config[:endpoint], "/") <> "/" <> path,
      aws_sigv4: [
        service: :s3,
        region: config[:region],
        access_key_id: config[:access_key_id],
        secret_access_key: config[:secret_access_key]
      ],
      retry: :transient
    )
    |> Req.merge(options)
    |> Req.merge(Application.get_env(:refmd, :s3_req_options, []))
    |> Req.request()
  end

  @impl true
  def put(key, data) do
    case request(:put, key, body: data, headers: [{"content-type", "application/octet-stream"}]) do
      {:ok, %{status: status}} when status in 200..299 -> :ok
      {:ok, response} -> {:error, {:status, response.status}}
      error -> error
    end
  end

  @impl true
  def get(key) do
    case request(:get, key, decode_body: false) do
      {:ok, %{status: 200, body: body}} -> {:ok, body}
      {:ok, %{status: 404}} -> {:error, :not_found}
      {:ok, response} -> {:error, {:status, response.status}}
      error -> error
    end
  end

  @impl true
  def delete(key) do
    case request(:delete, key) do
      {:ok, %{status: status}} when status in [200, 204, 404] -> :ok
      {:ok, response} -> {:error, {:status, response.status}}
      error -> error
    end
  end
end
