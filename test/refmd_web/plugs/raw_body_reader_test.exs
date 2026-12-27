defmodule RefmdWeb.Plugs.RawBodyReaderTest do
  use RefmdWeb.ConnCase, async: true

  alias RefmdWeb.Plugs.RawBodyReader

  test "preserves raw body on S2S paths across chunks, enforces 64 KiB presence cap, and delegates non-S2S" do
    conn = Plug.Test.conn(:put, "/_refmd/federation/v1/transactions/t1", ~s({"a":1}))
    assert {:ok, ~s({"a":1}), conn2} = RawBodyReader.read_body(conn, [])
    assert conn2.private[:refmd_raw_body] == ~s({"a":1})

    # Presence endpoint: exact 64 KiB fits, 64 KiB + 1 returns :more
    exact_64k = :binary.copy("a", 64 * 1024)
    p_exact = Plug.Test.conn(:put, "/_refmd/federation/v1/presence", exact_64k)
    assert {:ok, ^exact_64k, p_exact2} = RawBodyReader.read_body(p_exact, [])
    assert byte_size(p_exact2.private[:refmd_raw_body]) == 64 * 1024

    over_64k = :binary.copy("a", 64 * 1024 + 1)
    p_over = Plug.Test.conn(:put, "/_refmd/federation/v1/presence", over_64k)
    assert {:more, chunk1, p_over2} = RawBodyReader.read_body(p_over, [])
    assert p_over2.private[:refmd_raw_body] == chunk1
    assert {:more, _chunk2, _} = RawBodyReader.read_body(p_over2, [])

    other = Plug.Test.conn(:post, "/api/server", ~s({"x":1}))
    assert {:ok, ~s({"x":1}), _} = RawBodyReader.read_body(other, [])
  end
end
