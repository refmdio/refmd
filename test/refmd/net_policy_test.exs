defmodule Refmd.NetPolicyTest do
  use ExUnit.Case, async: true

  alias Refmd.NetPolicy

  test "classifies IPv4 private, reserved, special, and public ranges at exact boundaries" do
    blocked_v4 = [
      {0, 0, 0, 0},
      {0, 255, 255, 255},
      {10, 0, 0, 1},
      {10, 255, 255, 255},
      {100, 64, 0, 0},
      {100, 127, 255, 255},
      {127, 0, 0, 1},
      {127, 255, 255, 254},
      {169, 254, 169, 254},
      {172, 16, 0, 0},
      {172, 31, 255, 255},
      {192, 0, 0, 1},
      {192, 0, 2, 1},
      {192, 168, 0, 1},
      {198, 18, 0, 1},
      {198, 19, 255, 254},
      {198, 51, 100, 1},
      {203, 0, 113, 1},
      {224, 0, 0, 1},
      {240, 0, 0, 1},
      {255, 255, 255, 255}
    ]

    allowed_v4 = [
      {1, 1, 1, 1},
      {8, 8, 8, 8},
      {100, 63, 255, 255},
      {100, 128, 0, 0},
      {172, 15, 255, 255},
      {172, 32, 0, 0},
      {198, 17, 255, 255},
      {198, 20, 0, 0},
      {223, 255, 255, 254}
    ]

    for ip <- blocked_v4 do
      refute NetPolicy.public_ip?(ip), "expected #{inspect(ip)} to be blocked"
    end

    for ip <- allowed_v4 do
      assert NetPolicy.public_ip?(ip), "expected #{inspect(ip)} to be public"
    end

    assert NetPolicy.allowed_ip?({1, 1, 1, 1})
    assert NetPolicy.allowed_ip?({127, 0, 0, 1}, allow_loopback: true)
    refute NetPolicy.allowed_ip?({10, 0, 0, 1}, allow_loopback: true)
  end

  test "classifies IPv6, IPv4-mapped IPv6, and NAT64 prefixes" do
    blocked_v6 = [
      {0, 0, 0, 0, 0, 0, 0, 0},
      {0, 0, 0, 0, 0, 0, 0, 1},
      {0xFC00, 0, 0, 0, 0, 0, 0, 1},
      {0xFD12, 0x3456, 0, 0, 0, 0, 0, 1},
      {0xFE80, 0, 0, 0, 0, 0, 0, 1},
      {0xFF02, 0, 0, 0, 0, 0, 0, 1},
      {0x2001, 0x0DB8, 0, 0, 0, 0, 0, 1},
      {0x0100, 0, 0, 0, 0, 0, 0, 1},
      {0, 0, 0, 0, 0, 0xFFFF, 0x7F00, 0x0001},
      {0, 0, 0, 0, 0, 0xFFFF, 0x0A00, 0x0001},
      {0x0064, 0xFF9B, 0, 0, 0, 0, 0x7F00, 0x0001},
      {0x0064, 0xFF9B, 0, 0, 0, 0, 0xC0A8, 0x0101}
    ]

    allowed_v6 = [
      {0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111},
      {0, 0, 0, 0, 0, 0xFFFF, 0x0101, 0x0101},
      {0x0064, 0xFF9B, 0, 0, 0, 0, 0x0808, 0x0808}
    ]

    for ip <- blocked_v6 do
      refute NetPolicy.public_ip?(ip), "expected #{inspect(ip)} to be blocked"
    end

    for ip <- allowed_v6 do
      assert NetPolicy.public_ip?(ip), "expected #{inspect(ip)} to be public"
    end

    assert NetPolicy.allowed_ip?({0, 0, 0, 0, 0, 0, 0, 1}, allow_loopback: true)
    assert NetPolicy.allowed_ip?({0, 0, 0, 0, 0, 0xFFFF, 0x7F00, 0x0001}, allow_loopback: true)
  end

  test "screens local hostnames, host literals, and direct IP/localhost resolution" do
    assert NetPolicy.local_hostname?("localhost")
    assert NetPolicy.local_hostname?("app.LOCALHOST")
    assert NetPolicy.local_hostname?("localhost.")
    assert NetPolicy.local_hostname?("printer.local")
    assert NetPolicy.local_hostname?("db.internal")
    refute NetPolicy.local_hostname?("refmd.io")

    assert NetPolicy.loopback_hostname?("localhost")
    assert NetPolicy.loopback_hostname?("a.b.localhost")
    refute NetPolicy.loopback_hostname?("printer.local")

    refute NetPolicy.allowed_host_literal?("127.0.0.1")
    assert NetPolicy.allowed_host_literal?("127.0.0.1", allow_loopback: true)
    refute NetPolicy.allowed_host_literal?("[::1]")
    assert NetPolicy.allowed_host_literal?("[::1]", allow_loopback: true)
    assert NetPolicy.allowed_host_literal?("1.1.1.1")
    assert NetPolicy.allowed_host_literal?("example.com")

    assert {:ok, {1, 1, 1, 1}} = NetPolicy.resolve_and_validate("1.1.1.1")
    assert {:error, :blocked_ip} = NetPolicy.resolve_and_validate("127.0.0.1")

    assert {:ok, {127, 0, 0, 1}} =
             NetPolicy.resolve_and_validate("127.0.0.1", allow_loopback: true)

    assert {:ok, {127, 0, 0, 1}} =
             NetPolicy.resolve_and_validate("localhost", allow_loopback: true)
  end
end
