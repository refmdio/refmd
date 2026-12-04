defmodule RefmdWeb.ServerControllerTest do
  use RefmdWeb.ConnCase, async: false

  test "server information needs no authentication", %{conn: conn} do
    previous = Application.get_env(:refmd, Refmd.Sync.Retention)
    Application.put_env(:refmd, Refmd.Sync.Retention, trash_days: %{min: 7, max: 90, default: 14})
    on_exit(fn -> Application.put_env(:refmd, Refmd.Sync.Retention, previous || []) end)

    body = conn |> get("/api/server") |> json_response(200)
    assert body["protocol"] == 1
    assert "password" in body["login_methods"]
    assert body["retention"]["trash_days"] == %{"min" => 7, "max" => 90, "default" => 14}
    assert body["retention"]["history_days"]["default"] == 365
    assert body["limits"]["object_bytes"] == 8 * 1024 * 1024

    assert Refmd.Sync.Retention.period(:trash_days, 365) == 90
    assert Refmd.Sync.Retention.period(:trash_days, 1) == 7
  end

  test "oversized objects and submissions are rejected as too large" do
    alias Refmd.Sync.Codec
    assert Codec.decode_submission(<<16 * 1024 * 1024 + 1::32>>) == :too_large
    body = <<16::16, 8 * 1024 * 1024 + 1::32>>
    assert Codec.decode_submission(<<byte_size(body)::32, body::binary>>) == :too_large
    assert Codec.decode_submission(<<6::32, 16::16, 0::32>>) == :error
  end
end
