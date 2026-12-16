defmodule Refmd.Federation.Codec do
  @moduledoc """
  Shared wire-payload decoding helpers for S2S JSON payloads.
  """

  @doc """
  Decodes a bounded list of standard base64-encoded binaries.

  Options:
  - `:max` - maximum item count (default `256`).
  - `:non_empty` - reject empty decoded binaries (default `false`).
  - `:exact_bytes` - require each decoded binary to be exactly `n` bytes (default `nil`).
  """
  @spec decode_b64_list(term(), keyword()) :: {:ok, [binary()]} | {:error, :invalid}
  def decode_b64_list(list, opts \\ [])

  def decode_b64_list(list, opts) when is_list(list) do
    max = Keyword.get(opts, :max, 256)
    non_empty? = Keyword.get(opts, :non_empty, false)
    exact_bytes = Keyword.get(opts, :exact_bytes)

    if length(list) > max do
      {:error, :invalid}
    else
      Enum.reduce_while(list, {:ok, []}, fn item, {:ok, acc} ->
        with true <- is_binary(item),
             {:ok, bin} <- Base.decode64(item),
             true <- not non_empty? or byte_size(bin) > 0,
             true <- is_nil(exact_bytes) or byte_size(bin) == exact_bytes do
          {:cont, {:ok, [bin | acc]}}
        else
          _ -> {:halt, {:error, :invalid}}
        end
      end)
      |> case do
        {:ok, acc} -> {:ok, Enum.reverse(acc)}
        error -> error
      end
    end
  end

  def decode_b64_list(_other, _opts), do: {:error, :invalid}
end
