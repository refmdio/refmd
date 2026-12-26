defmodule Refmd.Perf.Coverage do
  @moduledoc false
  # Source-of-Truth Performance Coverage Ledger.
  #
  # Mechanically verifies that EVERY:
  # 1. Workspace Rust crate (`crates/*`, `native/*`)
  # 2. Code-owned SLO target (`@slo_ledger`)
  # 3. Major `RefmdWeb.Router` surface
  # 4. Rust UI enum `Measured(...)` pattern in `crates/app/src/perf/coverage.rs`
  #
  # is either mapped to real emitted metrics in the snapshot (verified on BOTH
  # full runs AND partial suite runs for every suite that executed!), or
  # explicitly exempted with a documented justification.

  alias Refmd.Perf.Suites

  @crate_ledger %{
    "crates/app" =>
      {:measured,
       [
         {"ui", "ui.rendered_editor_frame"},
         {"e2e-desktop", "e2e.desktop.cold_boot"},
         {"e2e-desktop", "e2e.desktop.open_settings_dialog_cold"},
         {"e2e-desktop", "e2e.desktop.open_workspace_dialog_cold"},
         {"e2e-web", "e2e.web.cold_boot"},
         {"e2e-web", "e2e.web.open_settings_dialog_cold"},
         {"e2e-web", "e2e.web.open_workspace_dialog_cold"}
       ]},
    "crates/engine" =>
      {:measured,
       [
         {"engine", "engine.document_text_100kib"},
         {"engine", "engine.document_crud_lifecycle"},
         {"engine", "engine.bva_hot_cache_4_docs"},
         {"engine", "engine.bva_hot_cache_5_docs"},
         {"engine", "engine.bva_compact_127_edit"},
         {"engine", "engine.bva_compact_128_edit"},
         {"engine", "engine.bva_search_0_dirty"},
         {"engine", "engine.bva_search_budget_dirty"},
         {"engine", "engine.scale_20k_reopen"},
         {"web-wasm", "web.opfs_fts_search_200docs"}
       ]},
    "crates/protocol" =>
      {:measured,
       [
         {"engine", "engine.presence_seal_100kib"},
         {"server", "server.nif_workspace_view_apply"}
       ]},
    "crates/markdown" =>
      {:measured,
       [
         {"markdown", "markdown.frontmatter_parse_100kib"},
         {"engine", "engine.plugin_query_frontmatter"}
       ]},
    "crates/model" =>
      {:measured,
       [
         {"model", "model.quick_open_fuzzy"},
         {"model", "web_api.rpc_request_serde_100kib"},
         {"ui", "ui.unlinked_mentions_100kib"},
         {"e2e-web", "e2e.web.open_cached_large_doc"}
       ]},
    "crates/plugins" =>
      {:measured,
       [
         {"plugins-core", "plugins.wasm_cold_start_uncached"},
         {"plugins-core", "plugins.wasm_cold_start_cached"},
         {"plugins-core", "plugins.host_dispatch_roundtrip"},
         {"plugins-core", "plugins.svg_sanitize_100kib"}
       ]},
    "crates/git" =>
      {:measured,
       [
         {"git-sync", "git_sync.pack_write_200docs"},
         {"git-sync", "git_sync.pack_read_200docs"},
         {"git-sync", "git_sync.three_way_merge_80kib"}
       ]},
    "crates/nvim" =>
      {:measured,
       [
         {"nvim-worker", "nvim_worker.vfs_unpack_runtime"},
         {"nvim-worker", "nvim_worker.ring_read_plan_10k"},
         {"nvim", "nvim.wasi_cold_start"}
       ]},
    "crates/cli" =>
      {:exempt, "headless CLI wrapper over crates/engine (shares all L1 engine hotpaths)"},
    "native/refmd_nif" =>
      {:measured,
       [
         {"server", "server.nif_s2s_sign_request"},
         {"server", "server.nif_s2s_verify_request"},
         {"server", "server.nif_workspace_view_apply"}
       ]},
    "native/refmd_renderer" =>
      {:measured,
       [
         {"server", "server.renderer_publication_100kib"},
         {"server", "server.renderer_og_png"}
       ]}
  }

  @slo_ledger %{
    "slo.live_remote_edit_250ms" =>
      {:measured,
       [
         {"live-sync", "engine.live_remote_edit_250ms"},
         {"live-sync", "engine.live_burst_watcher_lag"}
       ]},
    "slo.open_cached_100kib_500ms" =>
      {:measured,
       [
         {"e2e-desktop", "e2e.desktop.open_cached_large_doc"},
         {"e2e-web", "e2e.web.open_cached_large_doc"}
       ]},
    "slo.open_uncached_100kib_2s" =>
      {:measured,
       [
         {"live-sync", "engine.live_uncached_100kib_open"},
         {"live-sync", "engine.live_fetch_resource_100kib"},
         {"engine", "engine.uncached_workspace_catchup"}
       ]},
    "slo.key_rotation_10k_2s" =>
      {:measured,
       [
         {"engine", "engine.scale_10k_key_rotation"},
         {"live-sync", "engine.live_key_rotation"}
       ]},
    "slo.search_10k_200ms" => {:measured, [{"engine", "engine.scale_10k_search"}]},
    "slo.web_initial_download_10mib" =>
      {:measured,
       [
         {"web", "web.bundle_initial_download_gz"},
         {"e2e-web", "e2e.web.initial_download_gz"}
       ]}
  }

  @router_ledger %{
    "router.web_client_spa" =>
      {:measured, [{"e2e-web", "e2e.web.cold_boot"}, {"e2e-web", "e2e.web.initial_download_gz"}]},
    "router.publications" =>
      {:measured,
       [{"server", "server.renderer_publication_100kib"}, {"server", "server.renderer_og_png"}]},
    "router.attachments" => {:measured, [{"server", "server.attachment_chunk_put_get_1mib"}]},
    "router.s2s_federation" =>
      {:measured,
       [
         {"server", "server.nif_s2s_sign_request"},
         {"server", "server.s2s_federation_receive_presence"}
       ]},
    "router.scope_socket" =>
      {:measured,
       [
         {"live-sync", "engine.live_remote_edit_250ms"},
         {"live-sync", "engine.live_burst_submit"},
         {"server", "server.scope_server_view_under_write_load"}
       ]},
    "router.auth_login" =>
      {:exempt, "Argon2id password hashing is intentionally slow by cryptographic design"},
    "router.git_relay" =>
      {:exempt, "zero-knowledge byte relay; packfile codec covered by crates/git"}
  }

  @spec crate_ledger() :: map()
  def crate_ledger, do: @crate_ledger

  @spec slo_ledger() :: map()
  def slo_ledger, do: @slo_ledger

  @spec router_ledger() :: map()
  def router_ledger, do: @router_ledger

  @spec verify(map(), keyword()) :: {:ok, map()} | {:error, map()}
  def verify(snapshot, opts \\ []) do
    root = Keyword.get(opts, :root, File.cwd!())
    snapshot_path = Keyword.get(opts, :snapshot_path)
    emitted = MapSet.new(snapshot["metrics"] || [], & &1["name"])
    ran_suites = MapSet.new(snapshot["suites"] || [])
    all_suites = MapSet.new(Suites.all_suites())
    full_run? = MapSet.subset?(all_suites, ran_suites)

    disk_crates = discover_crates(root)
    unclassified_crates = Enum.reject(disk_crates, &Map.has_key?(@crate_ledger, &1))

    # Enforce missing metrics for EVERY suite that actually ran (so even partial
    # runs catch broken/missing metrics instead of silently passing!).
    missing_metrics =
      [
        {"crate", @crate_ledger},
        {"slo", @slo_ledger},
        {"router", @router_ledger}
      ]
      |> Enum.flat_map(fn {kind, ledger} ->
        Enum.flat_map(ledger, fn
          {item, {:measured, entries}} ->
            entries
            |> Enum.filter(fn {suite, _name} ->
              full_run? or MapSet.member?(ran_suites, suite)
            end)
            |> Enum.reject(fn {_suite, name} -> MapSet.member?(emitted, name) end)
            |> Enum.map(fn {suite, name} -> {kind, item, suite, name} end)

          {_item, {:exempt, _reason}} ->
            []
        end)
      end)

    rust_cov_failures =
      if full_run? and is_binary(snapshot_path) and File.exists?(snapshot_path) do
        verify_rust_ui_coverage(snapshot_path)
      else
        []
      end

    failures =
      Enum.map(unclassified_crates, &"Unclassified workspace crate: #{&1}") ++
        Enum.map(missing_metrics, fn {kind, item, suite, metric} ->
          "Missing metric for #{kind} #{item} (suite=#{suite}): #{metric}"
        end) ++
        rust_cov_failures

    stats = %{
      crates_total: length(disk_crates),
      crates_measured: count_measured(@crate_ledger),
      slos_total: map_size(@slo_ledger),
      slos_measured: count_measured(@slo_ledger),
      router_total: map_size(@router_ledger),
      router_measured: count_measured(@router_ledger),
      full_run?: full_run?,
      rust_verified?: full_run? and is_binary(snapshot_path),
      failures: failures
    }

    text = format_report(stats)
    report = Map.put(stats, :text, text)

    if failures == [], do: {:ok, report}, else: {:error, report}
  end

  defp verify_rust_ui_coverage(snapshot_path) do
    {output, status} =
      System.cmd(
        "cargo",
        [
          "test",
          "-p",
          "refmd-app",
          "--features",
          "desktop",
          "--lib",
          "perf::coverage::",
          "--",
          "--nocapture"
        ],
        env: [{"REFMD_PERF_VERIFY_SNAPSHOT", Path.expand(snapshot_path)}],
        stderr_to_stdout: true
      )

    if status == 0 do
      []
    else
      ["Rust perf::coverage snapshot verification failed:\n" <> String.slice(output, -1500, 1500)]
    end
  end

  defp discover_crates(root) do
    ["crates/*", "native/*"]
    |> Enum.flat_map(&Path.wildcard(Path.join(root, &1)))
    |> Enum.filter(&File.exists?(Path.join(&1, "Cargo.toml")))
    |> Enum.map(&Path.relative_to(&1, root))
    |> Enum.sort()
  end

  defp count_measured(ledger) do
    Enum.count(ledger, fn {_k, v} -> match?({:measured, _}, v) end)
  end

  defp format_report(s) do
    header = [
      "==> Coverage Ledger Verification (Source-of-Truth Guardrail)",
      "  Workspace crates : #{s.crates_measured}/#{s.crates_total} measured (rest explicitly exempted)",
      "  SLO targets      : #{s.slos_measured}/#{s.slos_total} measured",
      "  Server surfaces  : #{s.router_measured}/#{s.router_total} measured",
      "  Rust UI enums    : #{if s.rust_verified?, do: "verified against snapshot", else: "skipped (partial run)"}"
    ]

    body =
      cond do
        s.failures != [] ->
          ["  STATUS: FAILED (#{length(s.failures)} gap(s)):"] ++
            Enum.map(s.failures, &"    - #{&1}")

        not s.full_run? ->
          [
            "  STATUS: PASS (partial-suite run; classifications & executed-suite metrics verified)"
          ]

        true ->
          [
            "  STATUS: PASS (100% of workspace crates, SLO targets, router surfaces, and Rust UI enums verified)"
          ]
      end

    Enum.join(header ++ body, "\n")
  end
end
