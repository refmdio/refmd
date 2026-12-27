defmodule Refmd.Federation.CodecTest do
  use ExUnit.Case, async: true
  use ExUnitProperties

  alias Refmd.Federation.Codec

  test "enforces max count, non_empty, exact_bytes, base64 validity, and type checks" do
    assert {:ok, []} = Codec.decode_b64_list([])
    assert {:ok, [<<1, 2>>]} = Codec.decode_b64_list([Base.encode64(<<1, 2>>)])
    assert {:error, :invalid} = Codec.decode_b64_list("not-a-list")
    assert {:error, :invalid} = Codec.decode_b64_list([123])
    assert {:error, :invalid} = Codec.decode_b64_list(["!!!invalid!!!"])

    items = [Base.encode64("a"), Base.encode64("b")]
    assert {:ok, ["a", "b"]} = Codec.decode_b64_list(items, max: 2)
    assert {:error, :invalid} = Codec.decode_b64_list(items, max: 1)

    assert {:ok, [""]} = Codec.decode_b64_list([""], non_empty: false)
    assert {:error, :invalid} = Codec.decode_b64_list([""], non_empty: true)

    b47 = Base.encode64(:binary.copy(<<1>>, 47))
    b48 = Base.encode64(:binary.copy(<<1>>, 48))
    b49 = Base.encode64(:binary.copy(<<1>>, 49))
    assert {:error, :invalid} = Codec.decode_b64_list([b47], exact_bytes: 48)
    assert {:ok, [_]} = Codec.decode_b64_list([b48], exact_bytes: 48)
    assert {:error, :invalid} = Codec.decode_b64_list([b49], exact_bytes: 48)
  end

  property "decode_b64_list round-trips arbitrary binary lists within max" do
    check all(bins <- list_of(binary(min_length: 1, max_length: 32), max_length: 10)) do
      encoded = Enum.map(bins, &Base.encode64/1)
      assert {:ok, ^bins} = Codec.decode_b64_list(encoded, max: 10, non_empty: true)
    end
  end
end
