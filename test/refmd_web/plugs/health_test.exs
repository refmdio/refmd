defmodule RefmdWeb.Plugs.HealthTest do
  use RefmdWeb.ConnCase, async: false

  alias RefmdWeb.Plugs.Health

  test "serves GET/HEAD /healthz and restricts /readyz to private peers unless :public_readyz is enabled" do
    assert Health.init(foo: :bar) == [foo: :bar]

    hz_get = Plug.Test.conn(:get, "/healthz") |> Health.call([])
    assert hz_get.status == 200 and hz_get.halted and hz_get.resp_body == "ok\n"

    hz_head = Plug.Test.conn(:head, "/healthz") |> Health.call([])
    assert hz_head.status == 200 and hz_head.halted and hz_head.resp_body == ""

    rz_get = Plug.Test.conn(:get, "/readyz") |> Health.call([])
    assert rz_get.status == 200 and rz_get.halted and rz_get.resp_body == "ok\n"

    rz_head = Plug.Test.conn(:head, "/readyz") |> Health.call([])
    assert rz_head.status == 200 and rz_head.halted and rz_head.resp_body == ""

    # Public remote_ip is denied (404) when :public_readyz is false
    pub_conn =
      %{Plug.Test.conn(:get, "/readyz") | remote_ip: {203, 0, 113, 10}} |> Health.call([])

    assert pub_conn.status == 404 and pub_conn.resp_body == "Not found"

    pub_head =
      %{Plug.Test.conn(:head, "/readyz") | remote_ip: {203, 0, 113, 10}} |> Health.call([])

    assert pub_head.status == 404 and pub_head.resp_body == ""

    prev = Application.get_env(:refmd, :public_readyz)

    on_exit(fn ->
      if is_nil(prev),
        do: Application.delete_env(:refmd, :public_readyz),
        else: Application.put_env(:refmd, :public_readyz, prev)
    end)

    Application.put_env(:refmd, :public_readyz, true)

    pub_allowed =
      %{Plug.Test.conn(:get, "/readyz") | remote_ip: {203, 0, 113, 10}} |> Health.call([])

    assert pub_allowed.status == 200

    pass = Plug.Test.conn(:get, "/api/server") |> Health.call([])
    refute pass.halted
  end
end
