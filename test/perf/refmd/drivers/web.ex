defmodule Refmd.Perf.Drivers.Web do
  @moduledoc false
  # Layer 3 (`L3_e2e`) real-browser Web driver implementing `Refmd.Perf.Drivers.Client`
  # via `PerfHarness.BrowserCDP` + the opt-in `window.__refmdPerfCall` bridge
  # (`--features perf-harness-web`, zero bytes in production builds).
  #
  # - Runs identical Rust `crates/app/src/perf/harness` scenarios as Desktop.
  # - Excludes `/fonts/` via caller option on `BrowserCDP` (per req 2.3).
  # - Bypasses Service Workers on cold reload (`Network.setBypassServiceWorker`).
  # - Supports real-network throttling (50 Mbps down / 20 Mbps up / 100 ms RTT)
  #   applied to BOTH Page AND Dedicated Workers via `Target.setAutoAttach`.

  @behaviour Refmd.Perf.Drivers.Client

  alias PerfHarness.BrowserCDP
  alias Playwright.Page

  defstruct [:cdp_session, :base_url, :email, :password, :transfer]

  @impl true
  def platform, do: "web"

  @impl true
  def start(opts) do
    base_url = Keyword.fetch!(opts, :base_url)
    email = Keyword.fetch!(opts, :email)
    password = Keyword.fetch!(opts, :password)

    launch_opts = Keyword.put(opts, :exclude_url_substrings, ["/fonts/"])
    session = BrowserCDP.launch(launch_opts)

    try do
      sign_in!(session.page, base_url, email, password)

      BrowserCDP.set_bypass_service_worker(session, true)
      BrowserCDP.start_cold_transfer_capture(session, exclude_url_substrings: ["/fonts/"])

      t0 = System.monotonic_time(:nanosecond)
      Page.goto!(session.page, base_url <> "/", wait_until: :domcontentloaded, timeout: 60_000)
      wait_for_perf_bridge!(session.page)

      status =
        wait_for_status!(session.page, 60_000, fn st ->
          st["screen"] in ["needs_account", "workbench", "failed"]
        end)

      if status["screen"] == "failed" do
        raise "Web client failed on boot: #{inspect(status["failed_error"])}"
      end

      first_boot_ms = (System.monotonic_time(:nanosecond) - t0) / 1_000_000.0
      transfer = BrowserCDP.stop_cold_transfer_capture(session, false)
      BrowserCDP.set_bypass_service_worker(session, false)

      if status["screen"] == "needs_account" do
        _ =
          perf_rpc!(session.page, %{"cmd" => "complete_onboarding", "display_name" => "Perf User"})
      end

      wb_status =
        wait_for_status!(session.page, 60_000, fn st ->
          st["screen"] == "workbench" and st["shell_online"] == true and
            get_in(st, ["workbench", "online"]) == true
        end)

      assert_healthy!(session, wb_status)

      state = %__MODULE__{
        cdp_session: session,
        base_url: base_url,
        email: email,
        password: password,
        transfer: transfer
      }

      {:ok, state,
       %{
         "initial_boot_ms" => first_boot_ms,
         "initial_download_gz" => transfer.total_bytes,
         "initial_download_page_bytes" => transfer.page_bytes,
         "initial_download_worker_bytes" => transfer.worker_bytes,
         "initial_download_font_bytes" => transfer.excluded_bytes,
         "initial_download_files" => transfer.files,
         "initial_download_worker_files" => transfer.worker_files,
         "initial_download_top_urls" => transfer.top_urls,
         "attached_worker_count" => BrowserCDP.attached_worker_count(session),
         "live_server" => true
       }}
    rescue
      e ->
        BrowserCDP.close(session)
        reraise e, __STACKTRACE__
    end
  end

  @impl true
  def seed_workspace(state, spec) do
    resp =
      perf_rpc!(state.cdp_session.page, %{
        "cmd" => "seed_workspace",
        "doc_count" => spec.doc_count,
        "secondary_doc_count" => spec.secondary_doc_count,
        "tertiary_doc_count" => spec.tertiary_doc_count,
        "trashed_count" => spec.trashed_count,
        "history_revisions" => spec.history_revisions,
        "large_title" => spec.large_title,
        "large_body" => spec.large_body,
        "small_body" => spec.small_body
      })

    {:ok, state, resp}
  end

  @impl true
  def expand_tree(state, min_expanded_rows) do
    resp =
      perf_rpc!(state.cdp_session.page, %{
        "cmd" => "expand_tree",
        "min_expanded_rows" => min_expanded_rows
      })

    {:ok, state, resp}
  end

  @impl true
  def verify_state(state, contract_opts) do
    resp =
      perf_rpc!(state.cdp_session.page, Map.put(contract_opts, "cmd", "verify_state"))

    resp =
      Map.put(resp, "attached_worker_count", BrowserCDP.attached_worker_count(state.cdp_session))

    {:ok, state, resp}
  end

  @impl true
  def measure_cold_boot(state, doc_ref, iterations) do
    run_cold_reload(state, doc_ref, iterations, nil)
  end

  @doc false
  def measure_page_reload(state, doc_ref, iterations \\ 5) do
    page = state.cdp_session.page
    target_path = "/#{doc_ref["workspace"]}/#{doc_ref["large_doc"]}"

    # Ensure the live Chromium page is settled on the 207-doc workspace with
    # `large_doc` open at its deep-linked URL before measuring hot `Page.reload!`.
    current_path = Page.evaluate!(page, "() => location.pathname")

    if current_path != target_path do
      Page.goto!(page, state.base_url <> target_path,
        wait_until: :domcontentloaded,
        timeout: 90_000
      )

      wait_for_perf_bridge!(page)
    end

    _ =
      wait_for_status!(page, 90_000, fn s ->
        wb = s["workbench"] || %{}

        s["screen"] == "workbench" and
          s["shell_online"] == true and
          wb["online"] == true and
          wb["documents_loaded"] == true and
          wb["workspace"] == doc_ref["workspace"] and
          wb["active_doc"] == doc_ref["large_doc"] and
          (wb["doc_count"] || 0) >= doc_ref["doc_count"] and
          (wb["rendered_bytes"] || 0) >= doc_ref["large_bytes"] and
          wb["pending"] == false and
          (wb["in_flight_rpcs"] || 0) == 0
      end)

    samples =
      for _ <- 1..iterations do
        t0 = System.monotonic_time(:nanosecond)
        Page.reload!(page, wait_until: :domcontentloaded, timeout: 90_000)
        wait_for_perf_bridge!(page)

        st =
          wait_for_status!(page, 90_000, fn s ->
            wb = s["workbench"] || %{}

            s["screen"] == "workbench" and
              s["shell_online"] == true and
              wb["online"] == true and
              wb["documents_loaded"] == true and
              wb["workspace"] == doc_ref["workspace"] and
              wb["active_doc"] == doc_ref["large_doc"] and
              (wb["doc_count"] || 0) >= doc_ref["doc_count"] and
              (wb["rendered_bytes"] || 0) >= doc_ref["large_bytes"] and
              wb["pending"] == false and
              (wb["in_flight_rpcs"] || 0) == 0
          end)

        Page.evaluate!(page, "() => new Promise(r => requestAnimationFrame(r))")
        elapsed = (System.monotonic_time(:nanosecond) - t0) / 1_000_000.0
        assert_healthy!(state.cdp_session, st)
        elapsed
      end

    meta = %{
      opfs_persisted: true,
      cache_disabled: false,
      service_worker_bypassed: false,
      network_profile: "loopback",
      live_server: true,
      docs: doc_ref["doc_count"],
      bytes: doc_ref["large_bytes"],
      attached_worker_count: BrowserCDP.attached_worker_count(state.cdp_session),
      in_flight_rpcs: 0
    }

    {:ok, state, samples, meta}
  end

  @doc false
  def measure_throttled_reload_and_settings(state, doc_ref, reload_iters) do
    profile = %{
      latency_ms: 100,
      download_bps: 6_250_000,
      upload_bps: 2_500_000
    }

    {:ok, state, reload_samples, reload_meta} =
      run_cold_reload(state, doc_ref, reload_iters, profile)

    # Keep throttling active while measuring cold Settings open on real 100ms RTT!
    BrowserCDP.set_network_throttling(state.cdp_session, profile)

    try do
      {:ok, state, _} = expand_tree(state, doc_ref["doc_count"])

      settings_resp =
        perf_rpc!(state.cdp_session.page, %{
          "cmd" => "measure_settings_cold_and_warm",
          "warm_iterations" => 3,
          "sweep_iterations" => 1
        })

      workers = BrowserCDP.attached_worker_count(state.cdp_session)

      {:ok, state,
       %{
         reload_samples_ms: reload_samples,
         reload_meta: Map.put(reload_meta, :attached_worker_count, workers),
         settings_cold_samples_ms: settings_resp["cold_open_samples_ms"],
         settings_meta: %{
           network_profile: "50mbps_100ms_rtt",
           attached_worker_count: workers,
           cold_rpcs_completed: settings_resp["cold_rpcs_completed"],
           in_flight_rpcs: settings_resp["in_flight_rpcs"]
         }
       }}
    after
      BrowserCDP.set_network_throttling(state.cdp_session, nil)
    end
  end

  defp run_cold_reload(state, doc_ref, iterations, throttle_profile) do
    page = state.cdp_session.page
    BrowserCDP.set_cache_disabled(state.cdp_session, true)
    BrowserCDP.set_bypass_service_worker(state.cdp_session, true)

    if throttle_profile do
      BrowserCDP.set_network_throttling(state.cdp_session, throttle_profile)
    end

    try do
      samples =
        for _ <- 1..iterations do
          BrowserCDP.clear_browser_cache(state.cdp_session)
          t0 = System.monotonic_time(:nanosecond)
          Page.reload!(page, wait_until: :domcontentloaded, timeout: 90_000)
          wait_for_perf_bridge!(page)

          st =
            wait_for_status!(page, 90_000, fn s ->
              wb = s["workbench"] || %{}

              s["screen"] == "workbench" and
                s["shell_online"] == true and
                wb["online"] == true and
                wb["documents_loaded"] == true and
                (wb["doc_count"] || 0) >= doc_ref["doc_count"] and
                (wb["rendered_bytes"] || 0) >= doc_ref["large_bytes"] and
                wb["pending"] == false and
                (wb["in_flight_rpcs"] || 0) == 0
            end)

          Page.evaluate!(page, "() => new Promise(r => requestAnimationFrame(r))")
          elapsed = (System.monotonic_time(:nanosecond) - t0) / 1_000_000.0
          assert_healthy!(state.cdp_session, st)
          elapsed
        end

      meta = %{
        opfs_persisted: true,
        cache_disabled: true,
        service_worker_bypassed: true,
        live_server: true,
        docs: doc_ref["doc_count"],
        attached_worker_count: BrowserCDP.attached_worker_count(state.cdp_session),
        in_flight_rpcs: 0
      }

      meta =
        if throttle_profile,
          do: Map.put(meta, :network_profile, "50mbps_100ms_rtt"),
          else: Map.put(meta, :network_profile, "loopback")

      {:ok, state, samples, meta}
    after
      if throttle_profile do
        BrowserCDP.set_network_throttling(state.cdp_session, nil)
      end

      BrowserCDP.set_bypass_service_worker(state.cdp_session, false)
      BrowserCDP.set_cache_disabled(state.cdp_session, false)
    end
  end

  @impl true
  def measure_open_cached(state, doc_ref, iterations) do
    resp =
      perf_rpc!(state.cdp_session.page, %{
        "cmd" => "open_cached",
        "resource" => doc_ref["large_doc"],
        "other_resource" => doc_ref["other_doc"],
        "min_bytes" => doc_ref["large_bytes"],
        "iterations" => iterations
      })

    {:ok, state, resp["samples_ms"], %{}}
  end

  @impl true
  def measure_typing(state, iterations) do
    resp =
      perf_rpc!(state.cdp_session.page, %{
        "cmd" => "measure_typing",
        "iterations" => iterations
      })

    {:ok, state, resp["samples_ms"],
     %{
       save_p50_ms: resp["save_p50_ms"],
       save_p95_ms: resp["save_p95_ms"],
       mutate_p50_ms: resp["mutate_p50_ms"],
       draw_p50_ms: resp["draw_p50_ms"],
       draw_p95_ms: resp["draw_p95_ms"],
       work_p50_ms: resp["work_p50_ms"],
       work_p95_ms: resp["work_p95_ms"],
       vsync_p50_ms: resp["vsync_p50_ms"],
       vsync_p95_ms: resp["vsync_p95_ms"],
       dropped_vsyncs: resp["dropped_vsyncs"]
     }}
  end

  @impl true
  def measure_burst_typing(state, iterations) do
    resp =
      perf_rpc!(state.cdp_session.page, %{
        "cmd" => "measure_burst_typing",
        "keys" => iterations
      })

    {:ok, state, resp["samples_ms"],
     %{
       burst_keys: resp["burst_keys"],
       dropped_frames_16ms: resp["dropped_frames_16ms"],
       work_p50_ms: resp["work_p50_ms"],
       work_p95_ms: resp["work_p95_ms"],
       vsync_p50_ms: resp["vsync_p50_ms"],
       vsync_p95_ms: resp["vsync_p95_ms"],
       dropped_vsyncs: resp["dropped_vsyncs"]
     }}
  end

  @impl true
  def measure_scroll(state, iterations) do
    resp =
      perf_rpc!(state.cdp_session.page, %{
        "cmd" => "measure_scroll",
        "iterations" => iterations,
        "step_px" => 240.0
      })

    {:ok, state, resp["samples_ms"],
     %{
       work_p50_ms: resp["work_p50_ms"],
       work_p95_ms: resp["work_p95_ms"],
       vsync_p50_ms: resp["vsync_p50_ms"],
       vsync_p95_ms: resp["vsync_p95_ms"],
       dropped_vsyncs: resp["dropped_vsyncs"],
       worst_step: resp["worst_step"]
     }}
  end

  @impl true
  def measure_mode_sweep(state, iterations) do
    resp =
      perf_rpc!(state.cdp_session.page, %{
        "cmd" => "measure_mode_sweep",
        "iterations" => iterations
      })

    {:ok, state, resp["samples_ms"], %{modes_swept: resp["modes_swept"]}}
  end

  @impl true
  def measure_workspace_switch(state, doc_ref, iterations) do
    resp =
      perf_rpc!(state.cdp_session.page, %{
        "cmd" => "measure_workspace_switch",
        "workspace" => doc_ref["workspace"],
        "workspace_b" => doc_ref["workspace_b"],
        "doc_count" => doc_ref["doc_count"],
        "doc_count_b" => doc_ref["doc_count_b"],
        "min_expanded_rows" => doc_ref["doc_count"],
        "iterations" => iterations
      })

    {:ok, state, resp["samples_ms"],
     %{
       docs_a: resp["docs_a"],
       docs_b: resp["docs_b"],
       expanded_tree_rows: resp["expanded_tree_rows"],
       painted_tree_rows: resp["painted_tree_rows"]
     }}
  end

  @impl true
  def measure_document_crud(state, doc_ref, iterations) do
    resp =
      perf_rpc!(state.cdp_session.page, %{
        "cmd" => "measure_document_crud",
        "workspace" => doc_ref["workspace"],
        "folder" => doc_ref["folder"],
        "iterations" => iterations
      })

    {:ok, state, resp["samples_ms"], %{ops: resp["ops"]}}
  end

  @impl true
  def measure_search(state, doc_ref, spec, iterations) do
    resp =
      perf_rpc!(state.cdp_session.page, %{
        "cmd" => "measure_search",
        "other_resource" => doc_ref["other_doc"],
        "large_resource" => doc_ref["large_doc"],
        "large_bytes" => doc_ref["large_bytes"],
        "query_a" => spec.query_a,
        "query_b" => spec.query_b,
        "iterations" => iterations
      })

    {:ok, state, resp["samples_ms"], %{hits: resp["hits"], hits_cjk: resp["hits_cjk"]}}
  end

  @impl true
  def measure_sidebar_sweep(state, iterations) do
    resp =
      perf_rpc!(state.cdp_session.page, %{
        "cmd" => "measure_sidebar_sweep",
        "iterations" => iterations
      })

    {:ok, state, resp["samples_ms"], %{views_swept: resp["views_swept"]}}
  end

  @impl true
  def measure_settings_cold_and_warm(state, warm_iters, sweep_iters) do
    resp =
      perf_rpc!(state.cdp_session.page, %{
        "cmd" => "measure_settings_cold_and_warm",
        "warm_iterations" => warm_iters,
        "sweep_iterations" => sweep_iters
      })

    {:ok, state, resp}
  end

  @impl true
  def measure_workspace_dialog_cold_and_warm(state, warm_iters, sweep_iters) do
    resp =
      perf_rpc!(state.cdp_session.page, %{
        "cmd" => "measure_workspace_dialog_cold_and_warm",
        "warm_iterations" => warm_iters,
        "sweep_iterations" => sweep_iters
      })

    {:ok, state, resp}
  end

  @impl true
  def measure_overlays_sweep(state, iterations) do
    resp =
      perf_rpc!(state.cdp_session.page, %{
        "cmd" => "measure_overlays_sweep",
        "iterations" => iterations
      })

    {:ok, state, resp["samples_ms"], %{overlays_swept: resp["overlays_swept"]}}
  end

  @impl true
  def measure_memory(state) do
    assert_healthy!(state.cdp_session, perf_rpc!(state.cdp_session.page, %{"cmd" => "status"}))
    {bytes, meta} = BrowserCDP.measure_js_and_ua_memory(state.cdp_session)
    {:ok, state, bytes, meta}
  end

  @impl true
  def stop(state) do
    BrowserCDP.close(state.cdp_session)
    :ok
  end

  # ---- Helpers ----

  defp sign_in!(page, base_url, email, password) do
    Page.goto!(page, "#{base_url}/login/password?email=#{URI.encode_www_form(email)}",
      wait_until: :networkidle,
      timeout: 30_000
    )

    Page.fill!(page, "#sign-in-password", password)
    Page.click!(page, "form button:not([formaction])")

    Page.wait_for_function!(
      page,
      "() => !location.pathname.startsWith('/login')",
      nil,
      timeout: 30_000
    )
  end

  defp wait_for_perf_bridge!(page) do
    Page.wait_for_function!(
      page,
      "() => typeof window.__refmdPerfCall === 'function'",
      nil,
      timeout: 60_000
    )
  end

  defp perf_rpc!(page, payload) do
    encoded = JSON.encode!(payload)

    raw =
      Page.evaluate!(
        page,
        "async (msg) => await window.__refmdPerfCall(msg)",
        encoded
      )

    case JSON.decode!(raw) do
      %{"ok" => true, "result" => res} ->
        res

      %{"ok" => false, "error" => err} ->
        raise "Web perf-harness cmd #{payload["cmd"]} failed: #{err}"
    end
  end

  defp wait_for_status!(page, timeout_ms, pred) do
    deadline = System.monotonic_time(:millisecond) + timeout_ms
    do_wait_status(page, deadline, pred, nil)
  end

  defp do_wait_status(page, deadline, pred, last_status) do
    if System.monotonic_time(:millisecond) > deadline do
      raise "Timed out waiting for Web perf-harness status; last=#{inspect(last_status)}"
    end

    st = perf_rpc!(page, %{"cmd" => "status"})

    cond do
      st["screen"] == "failed" ->
        raise "Web client entered Screen::Failed: #{inspect(st["failed_error"])}"

      pred.(st) ->
        st

      true ->
        Process.sleep(10)
        do_wait_status(page, deadline, pred, st)
    end
  end

  defp assert_healthy!(session, status) do
    errs = BrowserCDP.errors(session)

    if errs.ws_failures != [] do
      raise "Web E2E detected WebSocket handshake failures (offline run refused!): #{inspect(errs.ws_failures)}"
    end

    if errs.page_errors != [] do
      raise "Web E2E detected uncaught browser page errors: #{inspect(errs.page_errors)}"
    end

    if status["screen"] == "failed" do
      raise "Web E2E entered Screen::Failed: #{inspect(status["failed_error"])}"
    end

    :ok
  end
end
