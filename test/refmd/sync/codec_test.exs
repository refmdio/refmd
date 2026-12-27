defmodule Refmd.Sync.CodecTest do
  use ExUnit.Case, async: true
  use ExUnitProperties

  alias Refmd.Sync.Codec

  test "rejects empty, truncated, zero-length, and trailing-garbage submissions" do
    assert Codec.decode_submission(<<>>) == :error
    assert Codec.decode_submission(<<0, 0, 1>>) == :error
    assert Codec.decode_submission(<<0::32>>) == :error
    assert Codec.decode_submission(<<6::32, 1::16, 0::32>>) == :error
    assert Codec.decode_submission(<<8::32, 1::16, 10::32, 0, 1>>) == :error
    valid = Codec.encode_submission([{1, <<42>>}])
    assert Codec.decode_submission(valid <> <<0>>) == :error
    assert Codec.decode_submission(<<1::32, 0, 0>>) == :error
  end

  test "enforces exact 8 MiB per-object and 16 MiB per-submission framing boundaries" do
    max_obj = Codec.max_object()
    max_sub = Codec.max_submission()
    assert max_obj == 8 * 1024 * 1024
    assert max_sub == 16 * 1024 * 1024

    exact_obj = :binary.copy(<<0xAB>>, max_obj)
    encoded_exact = Codec.encode_submission([{25, exact_obj}])
    assert {:ok, [{25, ^exact_obj}]} = Codec.decode_submission(encoded_exact)

    over_obj_body = <<25::16, max_obj + 1::32, 0::8>>

    assert Codec.decode_submission(<<byte_size(over_obj_body)::32, over_obj_body::binary>>) ==
             :too_large

    assert Codec.decode_submission(<<max_sub + 1::32, 0::8>>) == :too_large

    second_payload = :binary.copy(<<0xCD>>, max_obj - 12)
    exact_sub = Codec.encode_submission([{25, exact_obj}, {25, second_payload}])
    <<declared_len::32, _::binary>> = exact_sub
    assert declared_len == max_sub
    assert {:ok, [{25, ^exact_obj}, {25, ^second_payload}]} = Codec.decode_submission(exact_sub)
  end

  test "decode_id enforces exact 16-byte unpadded base64url" do
    id16 = :crypto.strong_rand_bytes(16)
    valid_b64 = Base.url_encode64(id16, padding: false)
    assert {:ok, ^id16} = Codec.decode_id(valid_b64)

    assert :error =
             Codec.decode_id(Base.url_encode64(:crypto.strong_rand_bytes(15), padding: false))

    assert :error =
             Codec.decode_id(Base.url_encode64(:crypto.strong_rand_bytes(17), padding: false))

    assert :error = Codec.decode_id("invalid!base64url!id!!")
    assert :error = Codec.decode_id("")
    assert :error = Codec.decode_id(nil)
    assert :error = Codec.decode_id(123)
  end

  test "encode_batch frames caught_up flag and object headers accurately" do
    assert Codec.encode_batch([], true) == <<0::32, 1::8>>
    assert Codec.encode_batch([], false) == <<0::32, 0::8>>

    batch = Codec.encode_batch([{7, 1_700_000_000_000, 25, <<1, 2, 3>>}], true)
    assert <<len::32, 7::64, 1_700_000_000_000::64, 25::16, 3::32, 1, 2, 3, 1::8>> = batch
    assert len == 25
  end

  property "submission encode/decode round-trips any non-empty list of non-empty objects" do
    obj_gen =
      gen all(
            type <- integer(0..65_535),
            bytes <- binary(min_length: 1, max_length: 256)
          ) do
        {type, bytes}
      end

    check all(objects <- list_of(obj_gen, min_length: 1, max_length: 12)) do
      encoded = Codec.encode_submission(objects)
      assert {:ok, ^objects} = Codec.decode_submission(encoded)
    end
  end

  property "decode_submission never raises on arbitrary binaries" do
    check all(bin <- binary(max_length: 512)) do
      result = Codec.decode_submission(bin)
      assert match?({:ok, _}, result) or result in [:error, :too_large]
    end
  end

  property "digest is deterministic SHA-384 (48 bytes) and sensitive to type or payload" do
    check all(
            t1 <- integer(0..65_535),
            t2 <- integer(0..65_535),
            b1 <- binary(min_length: 1, max_length: 64),
            b2 <- binary(min_length: 1, max_length: 64)
          ) do
      d1 = Codec.digest({t1, b1})
      d2 = Codec.digest({t2, b2})
      assert byte_size(d1) == 48
      assert d1 == Codec.digest({t1, b1})

      if {t1, b1} != {t2, b2} do
        refute d1 == d2
      end
    end
  end
end
