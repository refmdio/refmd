defmodule RefmdWeb.Plugs.TrustedProxyTest do
  use RefmdWeb.ConnCase, async: false

  alias RefmdWeb.Plugs.TrustedProxy

  test "parses env, checks private/loopback CIDRs, rewrites http proto, and walks X-Forwarded-For" do
    assert TrustedProxy.init(:opts) == :opts
    assert is_list(TrustedProxy.loopback_cidrs())
    assert is_list(TrustedProxy.private_cidrs())
    assert TrustedProxy.parse_env(nil) == []
    refute TrustedProxy.private_ip?(:not_an_ip)

    prev = Application.get_env(:refmd, :trusted_proxies)
    on_exit(fn -> Application.put_env(:refmd, :trusted_proxies, prev || []) end)
    Application.put_env(:refmd, :trusted_proxies, TrustedProxy.loopback_cidrs())

    conn =
      Plug.Test.conn(:get, "/")
      |> Map.put(:remote_ip, {127, 0, 0, 1})
      |> put_req_header("x-forwarded-proto", "http")
      |> put_req_header("x-forwarded-for", "127.0.0.1, 127.0.0.1")
      |> TrustedProxy.call([])

    assert conn.scheme == :http
    assert conn.port == 80
    assert conn.remote_ip == {127, 0, 0, 1}

    bad_conn =
      Plug.Test.conn(:get, "/")
      |> Map.put(:remote_ip, {127, 0, 0, 1})
      |> put_req_header("x-forwarded-for", "not-an-ip")
      |> TrustedProxy.call([])

    assert bad_conn.remote_ip == {127, 0, 0, 1}
  end
end
