defmodule RefmdWeb.MetricsControllerTest do
  use RefmdWeb.ConnCase, async: false

  setup do
    prev_metrics = Application.get_env(:refmd, :metrics_token)

    on_exit(fn ->
      if is_nil(prev_metrics),
        do: Application.delete_env(:refmd, :metrics_token),
        else: Application.put_env(:refmd, :metrics_token, prev_metrics)
    end)

    :ok
  end

  test "serves /metrics openly on loopback when unconfigured, rejects proxied requests, and enforces bearer token when configured" do
    Application.delete_env(:refmd, :metrics_token)
    assert build_conn() |> get("/metrics") |> response(200) =~ "refmd_"

    assert build_conn()
           |> put_req_header("x-forwarded-for", "203.0.113.5")
           |> get("/metrics")
           |> response(404)

    Application.put_env(:refmd, :metrics_token, "metrics-secret-token")
    assert build_conn() |> get("/metrics") |> response(404)

    metrics_resp =
      build_conn()
      |> put_req_header("authorization", "Bearer metrics-secret-token")
      |> get("/metrics")

    assert metrics_resp.status == 200
    assert metrics_resp.resp_body =~ "refmd_"
  end

  test "Metrics telemetry handler normalizes unknown HTTP methods and ignores unrecognized events" do
    alias RefmdWeb.Metrics

    assert :ok = Metrics.handle_event([:refmd, :unknown_event], %{}, %{}, nil)

    assert is_integer(
             Metrics.handle_event(
               [:phoenix, :endpoint, :stop],
               %{duration: 1_000},
               %{conn: %Plug.Conn{method: "PROPFIND", status: 200}},
               nil
             )
           )

    assert Metrics.scrape() =~ ~s(method="OTHER")
  end
end
