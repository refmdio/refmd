defmodule Refmd.Perf.HarnessTest do
  use ExUnit.Case, async: true

  alias PerfHarness.Schema
  alias Refmd.Perf.{Coverage, Workload}

  describe "PerfHarness.Schema quantile parity (Hyndman & Fan type 7)" do
    test "matches canonical linear interpolation values" do
      stats = Schema.compute_stats([40, 10, 30, 20])
      assert stats.n == 4
      assert_in_delta stats.min, 10.0, 1.0e-12
      assert_in_delta stats.p25, 17.5, 1.0e-12
      assert_in_delta stats.p50, 25.0, 1.0e-12
      assert_in_delta stats.p75, 32.5, 1.0e-12
      assert_in_delta stats.p95, 38.5, 1.0e-12
      assert_in_delta stats.max, 40.0, 1.0e-12
      assert_in_delta stats.iqr, 15.0, 1.0e-12
      assert_in_delta stats.mean, 25.0, 1.0e-12
    end

    test "handles single-sample distributions" do
      stats = Schema.compute_stats([42.5])
      assert stats.n == 1
      assert stats.p25 == 42.5
      assert stats.p50 == 42.5
      assert stats.p75 == 42.5
      assert stats.p95 == 42.5
      assert stats.iqr == 0.0
      assert stats.stddev == 0.0
    end
  end

  describe "Refmd.Perf.Workload document equivalence classes" do
    test "generates deterministic valid UTF-8 docs across all 4 classes and 3 size boundaries" do
      assert Workload.doc_classes() == [
               :prose_ascii,
               :dense_gfm_code,
               :cjk_multibyte,
               :heavy_frontmatter
             ]

      assert Workload.size_boundaries() == [10 * 1024, 100 * 1024, 1024 * 1024]

      for class <- Workload.doc_classes(), target <- Workload.size_boundaries() do
        doc1 = Workload.document(class, target)
        doc2 = Workload.document(class, target)

        assert doc1 == doc2, "expected deterministic output for #{class} at #{target}"
        assert String.valid?(doc1), "expected valid UTF-8 for #{class} at #{target}"
        assert byte_size(doc1) >= target, "#{class} produced #{byte_size(doc1)} < #{target}"

        assert byte_size(doc1) <= target + 4096,
               "#{class} overshot #{target} by #{byte_size(doc1) - target} bytes"

        case class do
          :prose_ascii ->
            assert String.contains?(doc1, "[[Note ")

          :dense_gfm_code ->
            assert String.contains?(doc1, "| Stage |")
            assert String.contains?(doc1, "- [x]")
            assert String.contains?(doc1, "```rust")

          :cjk_multibyte ->
            assert String.contains?(doc1, "暗号化検索テスト")
            assert byte_size(doc1) > String.length(doc1)

          :heavy_frontmatter ->
            assert String.starts_with?(doc1, "---\n")
            assert String.contains?(doc1, "prop_52: value_52_alpha")
        end
      end
    end
  end

  describe "Refmd.Perf.Coverage" do
    test "uses code-owned slo.* keys with zero permanent SLO exemptions" do
      slos = Coverage.slo_ledger()
      assert map_size(slos) >= 6

      for {key, status} <- slos do
        assert String.starts_with?(key, "slo."), "expected slo.* key, got #{inspect(key)}"
        assert match?({:measured, [_ | _]}, status), "SLO #{key} must be backed by metrics"
      end
    end

    test "verifies workspace crate classifications and partial suite metrics" do
      snapshot = %{
        "suites" => ["plugins-core", "markdown"],
        "metrics" => [
          %{"name" => "plugins.wasm_cold_start_uncached"},
          %{"name" => "plugins.wasm_cold_start_cached"},
          %{"name" => "plugins.host_dispatch_roundtrip"},
          %{"name" => "plugins.svg_sanitize_100kib"},
          %{"name" => "markdown.frontmatter_parse_100kib"}
        ]
      }

      assert {:ok, report} = Coverage.verify(snapshot)
      assert report.failures == []
      assert report.crates_total >= 10
    end

    test "reports missing metrics for an executed suite" do
      snapshot = %{
        "suites" => ["plugins-core"],
        "metrics" => [%{"name" => "plugins.wasm_cold_start_uncached"}]
      }

      assert {:error, report} = Coverage.verify(snapshot)
      assert Enum.any?(report.failures, &String.contains?(&1, "plugins.host_dispatch_roundtrip"))
    end
  end

  describe "Mix.Tasks.Refmd.Perf.clean_dir/1" do
    test "removes stale artifacts while preserving .gitkeep" do
      tmp = Path.join(System.tmp_dir!(), "refmd-perf-clean-#{System.unique_integer([:positive])}")
      File.mkdir_p!(Path.join(tmp, "nested"))
      File.write!(Path.join(tmp, ".gitkeep"), "")
      File.write!(Path.join(tmp, "latest.json"), "{}")
      File.write!(Path.join([tmp, "nested", "artifact.jsonl"]), "")

      try do
        removed = Mix.Tasks.Refmd.Perf.clean_dir(tmp)
        assert removed == 2
        assert File.exists?(Path.join(tmp, ".gitkeep"))
        refute File.exists?(Path.join(tmp, "latest.json"))
        refute File.exists?(Path.join(tmp, "nested"))
      after
        File.rm_rf!(tmp)
      end
    end
  end
end
