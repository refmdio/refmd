defmodule RefmdWeb.Plugs.HealthAndRawBodyTest do
  use RefmdWeb.ConnCase, async: true

  alias RefmdWeb.Plugs.{Health, RawBodyReader}

  test "RawBodyReader preserves raw body on S2S paths, enforces 64 KiB presence limit, and delegates non-S2S" do
    conn = Plug.Test.conn(:put, "/_refmd/federation/v1/transactions/t1", ~s({"a":1}))
    assert {:ok, ~s({"a":1}), conn2} = RawBodyReader.read_body(conn, [])
    assert conn2.private[:refmd_raw_body] == ~s({"a":1})

    # Presence endpoint > 64 KiB returns :more
    big = :binary.copy("a", 65 * 1024)
    pconn = Plug.Test.conn(:put, "/_refmd/federation/v1/presence", big)
    assert {:more, _chunk, _} = RawBodyReader.read_body(pconn, [])

    # Non-S2S delegates to AttestoPhoenix.DuplicateParameterGuard
    other = Plug.Test.conn(:post, "/api/server", ~s({"x":1}))
    assert {:ok, ~s({"x":1}), _} = RawBodyReader.read_body(other, [])
  end

  test "Health plug handles /healthz, /readyz, and passes through other paths" do
    hz = Plug.Test.conn(:get, "/healthz") |> Health.call([])
    assert hz.status == 200 and hz.halted

    rz = Plug.Test.conn(:get, "/readyz") |> Health.call([])
    assert rz.status == 200 and rz.halted

    pass = Plug.Test.conn(:get, "/api/server") |> Health.call([])
    refute pass.halted
  end
end
