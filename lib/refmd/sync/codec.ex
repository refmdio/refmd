defmodule Refmd.Sync.Codec do
  @moduledoc """
  The encodings of `Submission`, `Object`, and `ObjectBatch` (`docs/sync.md`,
  section 3.1). The protocol core decodes and verifies the structures that
  objects carry; this module only frames them.
  """

  @max_object 8 * 1024 * 1024
  @max_submission 16 * 1024 * 1024

  @doc "The largest object and submission (`docs/sync.md`, section 13)."
  def max_object, do: @max_object
  def max_submission, do: @max_submission

  @typedoc "An object's type and the encoding of the structure it carries."
  @type object :: {non_neg_integer(), binary()}

  @doc "Splits an encoded `Submission` into its objects."
  @spec decode_submission(binary()) :: {:ok, [object()]} | :error | :too_large
  def decode_submission(<<length::32, _::binary>>) when length > @max_submission, do: :too_large

  def decode_submission(<<length::32, body::binary-size(length)>>) when length > 0,
    do: decode_objects(body, [])

  def decode_submission(_), do: :error

  defp decode_objects(<<>>, acc), do: {:ok, Enum.reverse(acc)}

  defp decode_objects(<<_type::16, length::32, _::binary>>, _acc) when length > @max_object,
    do: :too_large

  defp decode_objects(<<type::16, length::32, bytes::binary-size(length), rest::binary>>, acc)
       when length > 0,
       do: decode_objects(rest, [{type, bytes} | acc])

  defp decode_objects(_, _), do: :error

  @doc "Encodes an `Object`."
  @spec encode_object(object()) :: binary()
  def encode_object({type, bytes}), do: <<type::16, byte_size(bytes)::32, bytes::binary>>

  @doc "Encodes a `Submission` of objects."
  @spec encode_submission([object()]) :: binary()
  def encode_submission(objects) do
    body = IO.iodata_to_binary(Enum.map(objects, &encode_object/1))
    <<byte_size(body)::32, body::binary>>
  end

  @doc """
  Encodes an `ObjectBatch` of `{position, stored_at, type, bytes}` tuples, with
  `stored_at` in milliseconds since the Unix epoch.
  """
  @spec encode_batch(
          [{non_neg_integer(), non_neg_integer(), non_neg_integer(), binary()}],
          boolean()
        ) ::
          binary()
  def encode_batch(objects, caught_up?) do
    body =
      objects
      |> Enum.map(fn {position, stored, type, bytes} ->
        [<<position::64, stored::64>>, encode_object({type, bytes})]
      end)
      |> IO.iodata_to_binary()

    <<byte_size(body)::32, body::binary, if(caught_up?, do: 1, else: 0)::8>>
  end

  @doc "The digest by which the server recognizes a resubmitted object."
  @spec digest(object()) :: binary()
  def digest(object), do: :crypto.hash(:sha384, encode_object(object))

  @doc "Decodes a 16-byte unpadded base64url identifier."
  @spec decode_id(term()) :: {:ok, <<_::128>>} | :error
  def decode_id(encoded) when is_binary(encoded) do
    case Base.url_decode64(encoded, padding: false) do
      {:ok, <<_::128>> = id} -> {:ok, id}
      _ -> :error
    end
  end

  def decode_id(_), do: :error
end
