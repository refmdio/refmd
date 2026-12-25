defmodule PerfHarness.Compare do
  @moduledoc false
  # Pure, Mix-free, application-agnostic performance comparison and regression
  # gating engine. Table rendering for summaries & parity lives in
  # `PerfHarness.Report`.

  alias PerfHarness.Report

  @default_min_abs_delta %{
    "ms" => 0.05,
    "us" => 50.0,
    "bytes" => 1024.0,
    "ratio" => 0.05,
    "count" => 1.0
  }

  @min_p95_gate_n 20

  @spec compare(map(), map(), String.t(), String.t(), keyword()) ::
          {:ok, map()} | {:error, String.t()}
  def compare(before_data, after_data, before_ref, after_ref, opts \\ []) do
    threshold = Keyword.get(opts, :threshold, 10.0)
    min_delta_ms = Keyword.get(opts, :min_delta_ms, @default_min_abs_delta["ms"])
    allow_mismatch = Keyword.get(opts, :allow_mismatch, false)
    workload_keys = Keyword.get(opts, :workload_keys, ~w(docs rows bytes nodes edges concurrency))
    meta_rules = Keyword.get(opts, :meta_rules, default_meta_rules())
    title = Keyword.get(opts, :title, "Perf Comparison")

    if before_data["mode"] != after_data["mode"] and not allow_mismatch do
      {:error,
       "Refusing to compare different modes (#{before_data["mode"]} vs #{after_data["mode"]}). Pass --allow-mismatch to override."}
    else
      {scope_suites, suite_note} = resolve_suite_scope(before_data, after_data, opts)

      before_metrics = filter_by_suites(before_data["metrics"] || [], scope_suites)
      after_metrics = filter_by_suites(after_data["metrics"] || [], scope_suites)

      before_map = Map.new(before_metrics, &{&1["name"], &1})
      after_map = Map.new(after_metrics, &{&1["name"], &1})

      all_names =
        (Map.keys(before_map) ++ Map.keys(after_map))
        |> Enum.uniq()
        |> Enum.sort()

      min_deltas = Map.put(@default_min_abs_delta, "ms", min_delta_ms)

      {lines, summary} =
        Enum.reduce(
          all_names,
          {[],
           %{
             improved: 0,
             regressed: 0,
             unchanged: 0,
             removed: 0,
             target_breaches: 0,
             mismatches: 0,
             unit_mismatches: 0
           }},
          fn name, {lines_acc, acc} ->
            b = Map.get(before_map, name)
            a = Map.get(after_map, name)

            {line, acc} =
              compare_metric(
                name,
                b,
                a,
                threshold,
                min_deltas,
                allow_mismatch,
                workload_keys,
                meta_rules,
                acc
              )

            {[line | lines_acc], acc}
          end
        )

      host_warn =
        if before_data["host"] != after_data["host"] do
          "  WARN: host metadata differs between snapshots\n"
        else
          ""
        end

      header =
        String.pad_trailing("Metric", 44) <>
          String.pad_leading("Before p50", 13) <>
          String.pad_leading("After p50", 13) <>
          String.pad_leading("Delta p50", 11) <>
          String.pad_leading("Before p95", 13) <>
          String.pad_leading("After p95", 13) <>
          String.pad_leading("Delta p95", 11) <>
          "  Notes"

      text =
        Enum.join(
          [
            "==> #{title}",
            "  Before: #{before_ref} (sha=#{before_data["git_sha"]}#{Report.dirty_tag(before_data)}, mode=#{before_data["mode"]}, at=#{before_data["recorded_at"]})",
            "  After : #{after_ref} (sha=#{after_data["git_sha"]}#{Report.dirty_tag(after_data)}, mode=#{after_data["mode"]}, at=#{after_data["recorded_at"]})"
          ] ++
            if(suite_note != "", do: ["  Scope : #{suite_note}"], else: []) ++
            if(host_warn != "", do: [String.trim_trailing(host_warn)], else: []) ++
            [
              "",
              header,
              String.duplicate("-", 138)
            ] ++
            Enum.reverse(lines) ++
            [
              String.duplicate("-", 138),
              "Summary (±#{threshold}%, floor #{min_delta_ms}ms): " <>
                "#{summary.improved} improved, #{summary.regressed} regressed (#{summary.removed} removed), " <>
                "#{summary.unchanged} unchanged, #{summary.target_breaches} over-target, " <>
                "#{summary.mismatches} workload-mismatch, #{summary.unit_mismatches} unit-mismatch"
            ],
          "\n"
        )

      {:ok, %{summary: summary, text: text}}
    end
  end

  @spec target_breached?(map()) :: boolean()
  def target_breached?(%{"target" => target} = m) when is_number(target) do
    val = gated_value(m)
    is_number(val) and val > target
  end

  def target_breached?(_), do: false

  defp gated_value(%{"n" => n, "p95" => p95})
       when is_integer(n) and n >= @min_p95_gate_n and is_number(p95),
       do: p95

  defp gated_value(%{"p50" => p50}) when is_number(p50), do: p50
  defp gated_value(_), do: nil

  defp compare_metric(name, nil, a, _threshold, _min_deltas, _allow, _wkeys, _rules, acc) do
    breach = target_breached?(a)

    notes =
      [Report.target_status(a), Report.format_meta_summary(a)]
      |> Enum.reject(&(&1 == ""))
      |> Enum.join(" | ")

    line =
      String.pad_trailing(name, 44) <>
        String.pad_leading("-", 13) <>
        String.pad_leading(Report.fmt_val(a["p50"], a["unit"]), 13) <>
        String.pad_leading("NEW", 11) <>
        String.pad_leading("-", 13) <>
        String.pad_leading(Report.fmt_val(a["p95"], a["unit"]), 13) <>
        String.pad_leading("NEW", 11) <>
        "  " <> notes

    {line,
     %{
       acc
       | unchanged: acc.unchanged + 1,
         target_breaches: acc.target_breaches + if(breach, do: 1, else: 0)
     }}
  end

  defp compare_metric(name, b, nil, _threshold, _min_deltas, _allow, _wkeys, _rules, acc) do
    line =
      String.pad_trailing(name, 44) <>
        String.pad_leading(Report.fmt_val(b["p50"], b["unit"]), 13) <>
        String.pad_leading("-", 13) <>
        String.pad_leading("REMOVED", 11) <>
        String.pad_leading(Report.fmt_val(b["p95"], b["unit"]), 13) <>
        String.pad_leading("-", 13) <>
        String.pad_leading("REMOVED", 11) <>
        "  MISSING (!)"

    {line, %{acc | removed: acc.removed + 1, regressed: acc.regressed + 1}}
  end

  defp compare_metric(name, b, a, threshold, min_deltas, allow_mismatch, wkeys, rules, acc) do
    b_unit = b["unit"] || "ms"
    a_unit = a["unit"] || "ms"

    if b_unit != a_unit do
      line =
        String.pad_trailing(name, 44) <>
          String.pad_leading(Report.fmt_val(b["p50"], b_unit), 13) <>
          String.pad_leading(Report.fmt_val(a["p50"], a_unit), 13) <>
          String.pad_leading("UNIT!", 11) <>
          String.pad_leading(Report.fmt_val(b["p95"], b_unit), 13) <>
          String.pad_leading(Report.fmt_val(a["p95"], a_unit), 13) <>
          String.pad_leading("UNIT!", 11) <>
          "  UNIT MISMATCH (#{b_unit} -> #{a_unit})"

      {line, %{acc | unit_mismatches: acc.unit_mismatches + 1}}
    else
      unit = a_unit
      b_meta = b["meta"] || %{}
      a_meta = a["meta"] || %{}
      workload_mismatch = workload_mismatched?(b_meta, a_meta, wkeys)

      d50 = pct_delta(b["p50"], a["p50"])
      d95 = pct_delta(b["p95"], a["p95"])
      floor = Map.get(min_deltas, unit, 0.0)
      gate_p95? = (a["n"] || 0) >= @min_p95_gate_n and (b["n"] || 0) >= @min_p95_gate_n

      p50_regressed = significant_regression?(b["p50"], a["p50"], d50, threshold, floor)

      p95_regressed =
        gate_p95? and significant_regression?(b["p95"], a["p95"], d95, threshold, floor)

      meta_regressed = rules.regressed?.(b_meta, a_meta)
      breach = target_breached?(a)

      p50_improved = significant_improvement?(b["p50"], a["p50"], d50, threshold, floor)

      p95_improved =
        gate_p95? and significant_improvement?(b["p95"], a["p95"], d95, threshold, floor)

      meta_improved = rules.improved?.(b_meta, a_meta)

      {tag, acc} =
        cond do
          workload_mismatch and not allow_mismatch ->
            {"WORKLOAD MISMATCH (!)", %{acc | mismatches: acc.mismatches + 1}}

          p50_regressed or p95_regressed or meta_regressed ->
            reasons =
              [
                if(p50_regressed, do: "p50"),
                if(p95_regressed, do: "p95"),
                if(meta_regressed, do: "meta")
              ]
              |> Enum.reject(&is_nil/1)
              |> Enum.join("+")

            {"REGRESSED(#{reasons}) (!)", %{acc | regressed: acc.regressed + 1}}

          p50_improved or p95_improved or meta_improved ->
            label =
              cond do
                p50_improved -> "FASTER (#{fmt_speedup(b["p50"], a["p50"])})"
                p95_improved -> "FASTER(p95 #{fmt_speedup(b["p95"], a["p95"])})"
                true -> "IMPROVED(meta)"
              end

            {label, %{acc | improved: acc.improved + 1}}

          true ->
            {"", %{acc | unchanged: acc.unchanged + 1}}
        end

      acc = %{acc | target_breaches: acc.target_breaches + if(breach, do: 1, else: 0)}
      meta_note = rules.diff_summary.(b_meta, a_meta)

      cv_note =
        if is_number(a["cv_pct"]) and a["cv_pct"] >= 25.0,
          do: "noisy(cv=#{Float.round(a["cv_pct"] / 1, 0)}%)",
          else: ""

      notes =
        [tag, Report.target_status(a), meta_note, cv_note]
        |> Enum.reject(&(&1 == ""))
        |> Enum.join(" | ")

      line =
        String.pad_trailing(name, 44) <>
          String.pad_leading(Report.fmt_val(b["p50"], unit), 13) <>
          String.pad_leading(Report.fmt_val(a["p50"], unit), 13) <>
          String.pad_leading(fmt_pct(d50), 11) <>
          String.pad_leading(Report.fmt_val(b["p95"], unit), 13) <>
          String.pad_leading(Report.fmt_val(a["p95"], unit), 13) <>
          String.pad_leading(fmt_pct(d95), 11) <>
          "  " <> notes

      {line, acc}
    end
  end

  defp resolve_suite_scope(before_data, after_data, opts) do
    case Keyword.get(opts, :suites) do
      list when is_list(list) and list != [] ->
        {MapSet.new(list), "explicit suites=#{Enum.join(list, ",")}"}

      _ ->
        b_suites = MapSet.new(before_data["suites"] || [])
        a_suites = MapSet.new(after_data["suites"] || [])

        cond do
          MapSet.size(b_suites) == 0 or MapSet.size(a_suites) == 0 ->
            {nil, ""}

          MapSet.equal?(b_suites, a_suites) ->
            {nil, ""}

          true ->
            common = MapSet.intersection(b_suites, a_suites)

            if MapSet.size(common) > 0 do
              names = common |> MapSet.to_list() |> Enum.sort() |> Enum.join(",")
              {common, "common suites only (#{names})"}
            else
              {nil, ""}
            end
        end
    end
  end

  defp filter_by_suites(metrics, nil), do: metrics

  defp filter_by_suites(metrics, suite_set) do
    Enum.filter(metrics, fn m -> MapSet.member?(suite_set, m["suite"]) end)
  end

  defp default_meta_rules do
    %{
      regressed?: fn _b, _a -> false end,
      improved?: fn _b, _a -> false end,
      diff_summary: fn _b, _a -> "" end
    }
  end

  defp significant_regression?(b, a, pct, threshold, floor)
       when is_number(b) and is_number(a) and is_number(pct) do
    pct >= threshold and a - b >= floor
  end

  defp significant_regression?(_, _, _, _, _), do: false

  defp significant_improvement?(b, a, pct, threshold, floor)
       when is_number(b) and is_number(a) and is_number(pct) do
    pct <= -threshold and b - a >= floor
  end

  defp significant_improvement?(_, _, _, _, _), do: false

  defp workload_mismatched?(b_meta, a_meta, keys) do
    Enum.any?(keys, fn key ->
      Map.get(b_meta, key) != Map.get(a_meta, key)
    end)
  end

  defp pct_delta(b, a) when is_number(b) and is_number(a) and b > 0, do: (a - b) / b * 100.0
  defp pct_delta(_, _), do: nil

  defp fmt_pct(nil), do: "-"

  defp fmt_pct(pct) do
    sign = if pct >= 0, do: "+", else: ""
    "#{sign}#{:erlang.float_to_binary(pct, decimals: 1)}%"
  end

  defp fmt_speedup(b, a) when is_number(b) and is_number(a) and a > 0 do
    "#{:erlang.float_to_binary(b / a, decimals: 2)}x"
  end

  defp fmt_speedup(_, _), do: ""
end
