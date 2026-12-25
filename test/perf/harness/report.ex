defmodule PerfHarness.Report do
  @moduledoc false
  # Pure, Mix-free table formatting for performance snapshot summaries,
  # same-layer cross-platform parity tables, and formatted metric values.

  alias PerfHarness.Compare

  @default_layer_order %{
    "L1_core" => 1,
    "L2_ui_plugins" => 2,
    "L3_e2e" => 3,
    "L4_server" => 4
  }

  @spec format_summary(map(), keyword()) :: String.t()
  def format_summary(snapshot, opts \\ []) do
    layer_order = Keyword.get(opts, :layer_order, @default_layer_order)

    metrics =
      (snapshot["metrics"] || [])
      |> Enum.sort_by(fn m ->
        {Map.get(layer_order, m["layer"], 99), m["platform"] || "", m["name"] || ""}
      end)

    header =
      String.pad_trailing("Layer", 14) <>
        String.pad_trailing("Plat", 8) <>
        String.pad_trailing("Persp", 10) <>
        String.pad_trailing("Metric", 42) <>
        String.pad_leading("n", 4) <>
        String.pad_leading("p50", 11) <>
        String.pad_leading("p95", 11) <>
        String.pad_leading("cv%", 6) <>
        String.pad_leading("target", 11) <>
        "  Notes"

    rows =
      Enum.map(metrics, fn m ->
        unit = m["unit"] || "ms"
        target_str = if is_number(m["target"]), do: fmt_val(m["target"], unit), else: "-"

        cv_str =
          if is_number(m["cv_pct"]) and (m["n"] || 0) > 1,
            do: "#{:erlang.float_to_binary(m["cv_pct"] / 1, decimals: 0)}%",
            else: "-"

        notes =
          [target_status(m), format_meta_summary(m)]
          |> Enum.reject(&(&1 == ""))
          |> Enum.join(" | ")

        String.pad_trailing(m["layer"] || "-", 14) <>
          String.pad_trailing(m["platform"] || "-", 8) <>
          String.pad_trailing(m["perspective"] || "-", 10) <>
          String.pad_trailing(m["name"] || "-", 42) <>
          String.pad_leading(Integer.to_string(m["n"] || 0), 4) <>
          String.pad_leading(fmt_val(m["p50"], unit), 11) <>
          String.pad_leading(fmt_val(m["p95"], unit), 11) <>
          String.pad_leading(cv_str, 6) <>
          String.pad_leading(target_str, 11) <>
          "  " <> notes
      end)

    Enum.join(
      [
        "==> Summary (sha=#{snapshot["git_sha"]}#{dirty_tag(snapshot)}, mode=#{snapshot["mode"]})",
        header,
        String.duplicate("-", 144) | rows
      ],
      "\n"
    )
  end

  @spec format_parity(map(), String.t(), list(tuple())) :: String.t()
  def format_parity(snapshot, ref_label, pairs) do
    metrics = snapshot["metrics"] || []

    grouped =
      metrics
      |> Enum.filter(fn m -> is_binary(m["scenario"]) and m["scenario"] != "" end)
      |> Enum.group_by(fn m -> {m["layer"] || "unknown", m["scenario"]} end)

    intro =
      "==> Same-Layer Cross-Platform Parity (#{ref_label})\n" <>
        "  sha=#{snapshot["git_sha"]}#{dirty_tag(snapshot)}, mode=#{snapshot["mode"]}, at=#{snapshot["recorded_at"]}\n"

    sections =
      Enum.flat_map(pairs, fn {layer, left_plat, right_plat, left_title, right_title} ->
        rows =
          grouped
          |> Enum.filter(fn {{l, _scenario}, ms} ->
            l == layer and
              Enum.any?(ms, &(&1["platform"] == left_plat)) and
              Enum.any?(ms, &(&1["platform"] == right_plat))
          end)
          |> Enum.sort_by(fn {{_l, scenario}, _} -> scenario end)

        if rows == [] do
          []
        else
          header =
            String.pad_trailing("Scenario", 32) <>
              String.pad_leading("#{left_plat} p50", 13) <>
              String.pad_leading("#{left_plat} p95", 13) <>
              String.pad_leading("#{right_plat} p50", 13) <>
              String.pad_leading("#{right_plat} p95", 13) <>
              String.pad_leading("Ratio(R/L)", 12) <>
              String.pad_leading("Target", 12) <>
              "  Status"

          lines =
            Enum.map(rows, fn {{_l, scenario}, ms} ->
              left = Enum.find(ms, &(&1["platform"] == left_plat))
              right = Enum.find(ms, &(&1["platform"] == right_plat))
              left_unit = left["unit"] || "ms"
              right_unit = right["unit"] || "ms"
              target = right["target"] || left["target"]

              comparable? =
                left["comparable"] != false and right["comparable"] != false and
                  left_unit == right_unit and
                  compatible_scopes?(left["meta"], right["meta"])

              ratio_str =
                if comparable? and is_number(left["p50"]) and is_number(right["p50"]) and
                     left["p50"] > 0 do
                  "#{:erlang.float_to_binary(right["p50"] / left["p50"], decimals: 2)}x"
                else
                  "n/a"
                end

              scope_note = if comparable?, do: nil, else: "non-comparable scope"

              status_parts =
                [
                  format_plat_status(left_plat, left),
                  format_plat_status(right_plat, right),
                  scope_note
                ]
                |> Enum.reject(&is_nil/1)
                |> Enum.join(" | ")

              String.pad_trailing(scenario, 32) <>
                String.pad_leading(fmt_val(left["p50"], left_unit), 13) <>
                String.pad_leading(fmt_val(left["p95"], left_unit), 13) <>
                String.pad_leading(fmt_val(right["p50"], right_unit), 13) <>
                String.pad_leading(fmt_val(right["p95"], right_unit), 13) <>
                String.pad_leading(ratio_str, 12) <>
                String.pad_leading(
                  if(is_number(target), do: fmt_val(target, right_unit), else: "-"),
                  12
                ) <>
                "  " <> status_parts
            end)

          [
            "--- Layer: #{layer}  [#{left_title}  vs  #{right_title}] ---",
            header,
            String.duplicate("-", 130) | lines
          ] ++ [""]
        end
      end)

    if sections == [] do
      intro <> "No shared multi-platform scenarios found in snapshot."
    else
      intro <> "\n" <> Enum.join(sections, "\n")
    end
  end

  @spec fmt_val(number() | nil, String.t()) :: String.t()
  def fmt_val(nil, _unit), do: "-"

  def fmt_val(val, "ms") when is_number(val),
    do: "#{:erlang.float_to_binary(val / 1, decimals: 2)} ms"

  def fmt_val(val, "us") when is_number(val),
    do: "#{:erlang.float_to_binary(val / 1, decimals: 1)} us"

  def fmt_val(val, "bytes") when is_number(val) and val >= 1_048_576,
    do: "#{:erlang.float_to_binary(val / 1_048_576, decimals: 2)} MiB"

  def fmt_val(val, "bytes") when is_number(val) and val >= 1024,
    do: "#{:erlang.float_to_binary(val / 1024, decimals: 1)} KiB"

  def fmt_val(val, "bytes") when is_number(val),
    do: "#{round(val)} B"

  def fmt_val(val, "ratio") when is_number(val),
    do: "#{:erlang.float_to_binary(val / 1, decimals: 2)}x"

  def fmt_val(val, unit) when is_number(val),
    do: "#{:erlang.float_to_binary(val / 1, decimals: 2)} #{unit}"

  @spec target_status(map()) :: String.t()
  def target_status(%{"target" => target} = m) when is_number(target) do
    if Compare.target_breached?(m), do: "OVER TARGET", else: "PASS"
  end

  def target_status(_), do: ""

  @spec format_meta_summary(map()) :: String.t()
  def format_meta_summary(%{"meta" => meta}) when is_map(meta) and map_size(meta) > 0 do
    meta
    |> Enum.reject(fn {_k, v} -> is_map(v) or is_list(v) end)
    |> Enum.sort()
    |> Enum.map_join(", ", fn {k, v} -> "#{k}=#{v}" end)
  end

  def format_meta_summary(_), do: ""

  @spec dirty_tag(map()) :: String.t()
  def dirty_tag(%{"git_dirty" => true}), do: "+dirty"
  def dirty_tag(_), do: ""

  defp format_plat_status(plat, m) do
    case target_status(m) do
      "" -> nil
      status -> "#{plat}:#{status}"
    end
  end

  defp compatible_scopes?(b_meta, a_meta) do
    case {get_in(b_meta || %{}, ["memory_scope"]), get_in(a_meta || %{}, ["memory_scope"])} do
      {nil, nil} -> true
      {s, s} -> true
      _ -> false
    end
  end
end
