defmodule Refmd.Perf.E2E.Runner do
  @moduledoc false
  # Compiled Layer 3 (`L3_e2e`) full-client scenario runner.
  #
  # Executes the EXACT SAME scenario contract (`Refmd.Perf.Drivers.Client`) and
  # deterministic workload (`Refmd.Perf.Workload`) against BOTH:
  # - `Refmd.Perf.Drivers.Desktop` (live Phoenix + OAuth2 PKCE/DPoP + GPUI window)
  # - `Refmd.Perf.Drivers.Web`     (live Phoenix + Chromium CDP + OPFS + Dedicated Workers)
  #
  # Enforces the State & Settle Contract before measuring UI flows and embeds
  # verifiable runtime evidence in every emitted metric `meta`.

  alias PerfHarness.Schema
  alias Refmd.Perf.Drivers.{Desktop, Web}
  alias Refmd.Perf.Workload

  def run do
    full? = System.get_env("REFMD_PERF_MODE") == "full"
    out_path = System.get_env("REFMD_PERF_OUT")

    targets =
      System.get_env("REFMD_PERF_E2E_TARGETS", "desktop,web")
      |> String.split(",", trim: true)

    spec = Workload.spec(full?)

    Enum.each(targets, fn
      "desktop" -> run_desktop(spec, full?, out_path)
      "web" -> run_web(spec, full?, out_path)
      other -> raise "Unknown E2E target: #{inspect(other)}"
    end)
  end

  defp run_desktop(spec, full?, out_path) do
    bin =
      System.get_env("REFMD_PERF_DESKTOP_BIN") ||
        Path.expand("target/perf-harness/release/desktop")

    plugin_dir =
      System.get_env("REFMD_PERF_PLUGIN_DIR") ||
        Path.expand("tmp/perf/plugins-desktop")

    port = String.to_integer(System.get_env("REFMD_PERF_SERVER_PORT", "4157"))
    base_url = "http://127.0.0.1:#{port}"

    unless File.exists?(bin) do
      raise "Desktop perf-harness binary not found at #{bin}"
    end

    data_dir =
      Path.join(System.tmp_dir!(), "refmd-perf-desktop-#{System.unique_integer([:positive])}")

    {email, password, confirmed} = create_temp_user!("perf-desktop")

    try do
      run_driver(
        Desktop,
        [
          desktop_bin: bin,
          data_dir: data_dir,
          plugin_dir: plugin_dir,
          base_url: base_url,
          email: email,
          password: password
        ],
        spec,
        full?,
        out_path
      )
    after
      File.rm_rf(data_dir)
      cleanup_user(confirmed)
    end
  end

  defp run_web(spec, full?, out_path) do
    port = String.to_integer(System.get_env("REFMD_PERF_SERVER_PORT", "4157"))
    base_url = "http://127.0.0.1:#{port}"
    {email, password, confirmed} = create_temp_user!("perf-web")

    try do
      run_driver(
        Web,
        [base_url: base_url, email: email, password: password],
        spec,
        full?,
        out_path
      )
    after
      cleanup_user(confirmed)
    end
  end

  defp create_temp_user!(prefix) do
    email = "#{prefix}-#{System.unique_integer([:positive])}@example.com"
    password = "PerfBenchmarkPassword123!"
    {:ok, user} = Refmd.Accounts.register_with_password(email, password, password)
    {:ok, confirmed} = Refmd.Accounts.confirm_user(user, true)
    {email, password, confirmed}
  end

  defp cleanup_user(user) do
    try do
      Refmd.Accounts.delete_user!(user)
    rescue
      _ -> :ok
    end
  end

  defp run_driver(driver_mod, start_opts, spec, full?, out_path) do
    plat = driver_mod.platform()
    suite = "e2e-#{plat}"
    doc_bytes = byte_size(spec.large_body)

    {:ok, state, boot_info} = driver_mod.start(start_opts)
    {:ok, state_holder} = Agent.start_link(fn -> state end)

    put_state = fn s ->
      Agent.update(state_holder, fn _ -> s end)
      s
    end

    try do
      if is_number(boot_info["initial_download_gz"]) do
        Schema.emit_scalar(
          suite: suite,
          layer: "L3_e2e",
          perspective: "invariant",
          platform: plat,
          scenario: nil,
          comparable: false,
          name: "e2e.#{plat}.initial_download_gz",
          label:
            "Initial Web download compressed across Page + Workers excl. /fonts/ (req 2.3 <= 10 MiB)",
          unit: "bytes",
          value: boot_info["initial_download_gz"],
          target: 10 * 1_048_576,
          out_path: out_path,
          meta: %{
            files: boot_info["initial_download_files"],
            worker_files: boot_info["initial_download_worker_files"],
            page_mib: Float.round((boot_info["initial_download_page_bytes"] || 0) / 1_048_576, 2),
            worker_mib:
              Float.round((boot_info["initial_download_worker_bytes"] || 0) / 1_048_576, 2),
            font_mib: Float.round((boot_info["initial_download_font_bytes"] || 0) / 1_048_576, 2),
            attached_worker_count: boot_info["attached_worker_count"] || 0,
            top_urls: boot_info["initial_download_top_urls"] || []
          }
        )
      end

      {:ok, state, doc_ref} = driver_mod.seed_workspace(state, spec)
      state = put_state.(state)

      # 1. Cold boot / reload into persisted multi-doc workspace + restored large doc
      boot_iters = if full?, do: 5, else: 3

      {:ok, state, boot_samples, boot_meta} =
        driver_mod.measure_cold_boot(state, doc_ref, boot_iters)

      state = put_state.(state)

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "cold_boot",
        name: "e2e.#{plat}.cold_boot",
        label: "Cold boot/reload -> live sync + multi-doc workspace + large doc (#{plat})",
        samples: boot_samples,
        out_path: out_path,
        meta: boot_meta
      )

      # 1b. Web hot browser `page.reload()` (`pagehide` instant teardown + deep-linked note)
      # and real-network (50 Mbps / 100 ms RTT via Page + Dedicated Worker CDP throttling)
      state =
        if driver_mod == Web do
          {:ok, state, page_reload_samples, page_reload_meta} =
            Web.measure_page_reload(state, doc_ref, 5)

          state = put_state.(state)

          Schema.emit_samples(
            suite: suite,
            layer: "L3_e2e",
            perspective: "e2e",
            platform: plat,
            scenario: nil,
            comparable: false,
            name: "e2e.web.page_reload",
            label:
              "Hot browser page.reload() -> pagehide teardown + workbench + large doc rendered",
            samples: page_reload_samples,
            out_path: out_path,
            meta: page_reload_meta
          )

          throttled_iters = if full?, do: 3, else: 2

          {:ok, state, throttled} =
            Web.measure_throttled_reload_and_settings(state, doc_ref, throttled_iters)

          state = put_state.(state)

          Schema.emit_samples(
            suite: suite,
            layer: "L3_e2e",
            perspective: "e2e",
            platform: plat,
            scenario: nil,
            comparable: false,
            name: "e2e.web.cold_boot_throttled",
            label: "Cold reload under 50Mbps/100ms RTT (Page + Dedicated Worker throttled)",
            samples: throttled.reload_samples_ms,
            out_path: out_path,
            meta: throttled.reload_meta
          )

          Schema.emit_samples(
            suite: suite,
            layer: "L3_e2e",
            perspective: "e2e",
            platform: plat,
            scenario: nil,
            comparable: false,
            name: "e2e.web.open_settings_dialog_cold_throttled",
            label: "Cold open Settings dialog under 50Mbps/100ms RTT -> RPCs settled",
            samples: throttled.settings_cold_samples_ms,
            out_path: out_path,
            meta: throttled.settings_meta
          )

          state
        else
          state
        end

      # Enforce full State & Settle Contract after cold reload BEFORE UI scenarios!
      {:ok, state, _tree_info} = driver_mod.expand_tree(state, doc_ref["doc_count"])
      state = put_state.(state)

      {:ok, state, evidence} =
        driver_mod.verify_state(state, %{
          "min_workspaces" => 4,
          "min_expanded_rows" => doc_ref["doc_count"],
          "min_enabled_plugins" => 3,
          "require_online" => true
        })

      state = put_state.(state)

      base_evidence = %{
        live_server: true,
        viewport_w: evidence["viewport_w"],
        viewport_h: evidence["viewport_h"],
        workspaces: evidence["workspaces"],
        docs: doc_ref["doc_count"],
        expanded_tree_rows: evidence["expanded_tree_rows"],
        painted_tree_rows: evidence["painted_tree_rows"],
        enabled_plugins: evidence["enabled_plugins"],
        unindexed_documents: evidence["unindexed_documents"],
        in_flight_rpcs: evidence["in_flight_rpcs"]
      }

      base_evidence =
        if is_integer(evidence["db_objects"]),
          do: Map.put(base_evidence, :db_objects, evidence["db_objects"]),
          else: base_evidence

      # 2. Open cached large doc -> rendered frame (req 2.3 <= 500 ms)
      {:ok, state, open_samples, open_meta} = driver_mod.measure_open_cached(state, doc_ref, 20)
      state = put_state.(state)

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "open_cached_large_doc",
        name: "e2e.#{plat}.open_cached_large_doc",
        label: "Open cached large doc -> rendered frame (#{plat})",
        samples: open_samples,
        target: 500.0,
        out_path: out_path,
        meta: Map.merge(base_evidence, Map.merge(%{bytes: doc_bytes}, open_meta))
      )

      # 3. Single keystroke typing -> durable CRDT/SQLite save + presented frame (<= 100 ms).
      #    `editor_typing_large_doc` awaits asynchronous durable CRDT + SQLite `fdatasync`
      #    persistence with `PRAGMA synchronous = FULL` (docs/storage.md §5; on Web OPFS
      #    `DELETE` journal mode this commits synchronously to OPFS), while 60fps UI frame
      #    responsiveness is strictly gated at 16.67 ms by `editor_burst_typing_large_doc`
      #    (and reported via `work_p95_ms` in meta).
      {:ok, state, type_samples, type_meta} = driver_mod.measure_typing(state, 20)
      state = put_state.(state)

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "editor_typing_large_doc",
        name: "e2e.#{plat}.editor_typing_large_doc",
        label: "Keystroke -> CRDT/save -> presented frame on large doc (#{plat})",
        samples: type_samples,
        target: 100.0,
        out_path: out_path,
        meta: Map.merge(%{bytes: doc_bytes}, type_meta)
      )

      # 3b. Continuous burst typing (no 100ms cooldown drain — tests real debounce/pipeline)
      {:ok, state, burst_samples, burst_meta} = driver_mod.measure_burst_typing(state, 30)
      state = put_state.(state)

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "editor_burst_typing_large_doc",
        name: "e2e.#{plat}.editor_burst_typing_large_doc",
        label: "Continuous burst typing per-keystroke frame latency on large doc (#{plat})",
        samples: burst_samples,
        target: 16.67,
        out_path: out_path,
        meta: Map.merge(%{bytes: doc_bytes}, burst_meta)
      )

      # 4. Scroll 240px step -> presented frame (60fps = 16.67 ms)
      {:ok, state, scroll_samples, scroll_meta} = driver_mod.measure_scroll(state, 20)
      state = put_state.(state)

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "editor_scroll_large_doc",
        name: "e2e.#{plat}.editor_scroll_large_doc",
        label: "240px scroll step -> presented frame on large doc (#{plat})",
        samples: scroll_samples,
        target: 16.67,
        out_path: out_path,
        meta: Map.merge(%{bytes: doc_bytes}, scroll_meta)
      )

      # 5. Mode sweep (Rendered -> Source -> Preview -> Rendered)
      {:ok, state, mode_samples, mode_meta} = driver_mod.measure_mode_sweep(state, 10)
      state = put_state.(state)

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "mode_sweep",
        name: "e2e.#{plat}.mode_sweep",
        label: "Full editor Mode sweep (Source+Preview+Rendered on large doc, #{plat})",
        samples: mode_samples,
        out_path: out_path,
        meta: Map.merge(%{bytes: doc_bytes}, mode_meta)
      )

      # 6. Multi-doc workspace switch (expanded tree verified!)
      {:ok, state, ws_samples, ws_meta} = driver_mod.measure_workspace_switch(state, doc_ref, 10)
      state = put_state.(state)

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "workspace_switch",
        name: "e2e.#{plat}.workspace_switch",
        label: "Switch to populated multi-doc workspace -> expanded tree painted (#{plat})",
        samples: ws_samples,
        out_path: out_path,
        meta: ws_meta
      )

      # 7. Full Document CRUD lifecycle
      {:ok, state, crud_samples, crud_meta} = driver_mod.measure_document_crud(state, doc_ref, 10)
      state = put_state.(state)

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "document_crud_lifecycle",
        name: "e2e.#{plat}.document_crud_lifecycle",
        label: "Document CRUD lifecycle (create+edit+rename+move+trash+restore, #{plat})",
        samples: crud_samples,
        out_path: out_path,
        meta: crud_meta
      )

      # 8. Search multi-doc workspace (ASCII + CJK queries)
      {:ok, state, search_samples, search_meta} =
        driver_mod.measure_search(state, doc_ref, spec, 20)

      state = put_state.(state)

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "search_workspace",
        name: "e2e.#{plat}.search_workspace",
        label: "FTS5 search query (ASCII + CJK) -> rendered results (#{plat})",
        samples: search_samples,
        out_path: out_path,
        meta: Map.merge(%{docs: doc_ref["doc_count"]}, search_meta)
      )

      # 9. Sidebar views sweep
      {:ok, state, sb_samples, sb_meta} = driver_mod.measure_sidebar_sweep(state, 10)
      state = put_state.(state)

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "sidebar_views_sweep",
        name: "e2e.#{plat}.sidebar_views_sweep",
        label: "Full LeftView + RightView sidebar sweep (#{plat})",
        samples: sb_samples,
        out_path: out_path,
        meta: Map.merge(%{docs: doc_ref["doc_count"]}, sb_meta)
      )

      # 10. Settings dialog: COLD open (cached panels cleared) + WARM reopen + all-pages sweep
      {:ok, state, settings_res} = driver_mod.measure_settings_cold_and_warm(state, 10, 5)
      state = put_state.(state)

      settings_meta =
        Map.merge(base_evidence, %{
          pages_swept: settings_res["pages_swept"],
          cold_rpcs_completed: settings_res["cold_rpcs_completed"],
          warm_rpcs_completed: settings_res["warm_rpcs_completed"],
          in_flight_rpcs: settings_res["in_flight_rpcs"]
        })

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "open_settings_dialog_cold",
        name: "e2e.#{plat}.open_settings_dialog_cold",
        label: "Cold open Settings dialog -> all panel RPCs settled (#{plat})",
        samples: settings_res["cold_open_samples_ms"],
        out_path: out_path,
        meta: settings_meta
      )

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "open_settings_dialog_warm",
        name: "e2e.#{plat}.open_settings_dialog_warm",
        label: "Warm reopen Settings dialog -> refresh RPCs settled (#{plat})",
        samples: settings_res["warm_open_samples_ms"],
        out_path: out_path,
        meta: settings_meta
      )

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "settings_all_pages_sweep",
        name: "e2e.#{plat}.settings_all_pages_sweep",
        label: "Sweep EVERY registered Settings page -> RPCs settled (#{plat})",
        samples: settings_res["sweep_samples_ms"],
        out_path: out_path,
        meta: settings_meta
      )

      # 11. Workspace Settings Dialog: COLD open + WARM reopen + all 8+ pages sweep (incl. plugin:org.refmd.slides)
      {:ok, state, ws_dlg_res} = driver_mod.measure_workspace_dialog_cold_and_warm(state, 10, 5)
      state = put_state.(state)

      ws_dlg_meta =
        Map.merge(base_evidence, %{
          pages_swept: ws_dlg_res["pages_swept"],
          cold_rpcs_completed: ws_dlg_res["cold_rpcs_completed"],
          warm_rpcs_completed: ws_dlg_res["warm_rpcs_completed"],
          rendered_plugins: ws_dlg_res["rendered_plugins"] || [],
          in_flight_rpcs: ws_dlg_res["in_flight_rpcs"]
        })

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "open_workspace_dialog_cold",
        name: "e2e.#{plat}.open_workspace_dialog_cold",
        label: "Cold open Workspace dialog -> General/Members/Sharing RPCs settled (#{plat})",
        samples: ws_dlg_res["cold_open_samples_ms"],
        out_path: out_path,
        meta: ws_dlg_meta
      )

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "open_workspace_dialog_warm",
        name: "e2e.#{plat}.open_workspace_dialog_warm",
        label: "Warm reopen Workspace dialog -> refresh RPCs settled (#{plat})",
        samples: ws_dlg_res["warm_open_samples_ms"],
        out_path: out_path,
        meta: ws_dlg_meta
      )

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "workspace_dialog_all_pages_sweep",
        name: "e2e.#{plat}.workspace_dialog_all_pages_sweep",
        label: "Sweep EVERY Workspace dialog page incl. Trash & plugin settings (#{plat})",
        samples: ws_dlg_res["sweep_samples_ms"],
        out_path: out_path,
        meta: ws_dlg_meta
      )

      # 12. Overlays sweep
      {:ok, state, overlay_samples, overlay_meta} = driver_mod.measure_overlays_sweep(state, 10)
      state = put_state.(state)

      Schema.emit_samples(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "overlays_sweep",
        name: "e2e.#{plat}.overlays_sweep",
        label: "Command Palette + Quick Open + Graph View sweep (#{plat})",
        samples: overlay_samples,
        out_path: out_path,
        meta: Map.merge(%{docs: doc_ref["doc_count"]}, overlay_meta)
      )

      # 13. Memory footprint (marked comparable: false)
      {:ok, state, mem_bytes, mem_meta} = driver_mod.measure_memory(state)
      put_state.(state)

      Schema.emit_scalar(
        suite: suite,
        layer: "L3_e2e",
        perspective: "e2e",
        platform: plat,
        scenario: "memory_footprint",
        comparable: false,
        name: "e2e.#{plat}.memory_footprint",
        label: "Client memory footprint after E2E scenarios (#{plat})",
        unit: "bytes",
        value: mem_bytes,
        out_path: out_path,
        meta: mem_meta
      )
    after
      latest = Agent.get(state_holder, & &1)
      Agent.stop(state_holder)
      driver_mod.stop(latest)
    end
  end
end
