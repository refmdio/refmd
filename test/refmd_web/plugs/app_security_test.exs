defmodule RefmdWeb.Plugs.AppSecurityTest do
  use RefmdWeb.ConnCase, async: false

  setup do
    prev_git = Application.get_env(:refmd, :git_relay)
    on_exit(fn -> Application.put_env(:refmd, :git_relay, prev_git || []) end)
    :ok
  end

  test "includes external git relay URL in CSP connect-src and handles HTTPS scheme" do
    Application.put_env(:refmd, :git_relay,
      enabled: true,
      url: "wss://relay.example:8443/ws"
    )

    csp_conn =
      Plug.Test.conn(:get, "/")
      |> Map.put(:scheme, :https)
      |> Map.put(:port, 443)
      |> RefmdWeb.Plugs.AppSecurity.call([])

    [csp] = get_resp_header(csp_conn, "content-security-policy")
    assert csp =~ "wss://relay.example:8443"
    assert csp =~ "wss://www.example.com"
  end
end
