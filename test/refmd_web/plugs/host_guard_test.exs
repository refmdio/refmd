defmodule RefmdWeb.Plugs.HostGuardTest do
  use RefmdWeb.ConnCase, async: false

  alias RefmdWeb.Plugs.HostGuard

  test "initializes, rejects empty host, and allows sitemap/favicon on publication host" do
    assert HostGuard.init(:opts) == :opts

    prev_pub = Application.get_env(:refmd, :publication_host)

    on_exit(fn ->
      if is_nil(prev_pub),
        do: Application.delete_env(:refmd, :publication_host),
        else: Application.put_env(:refmd, :publication_host, prev_pub)
    end)

    empty_host = Plug.Test.conn(:get, "/") |> Map.put(:host, "") |> HostGuard.call([])
    assert empty_host.status == 400 and empty_host.halted

    Application.put_env(:refmd, :publication_host, "pages.example.com")

    for path <- ["/sitemap.xml", "/favicon.ico"] do
      c =
        Plug.Test.conn(:get, path)
        |> Map.put(:host, "pages.example.com")
        |> HostGuard.call([])

      refute c.halted
    end
  end
end
