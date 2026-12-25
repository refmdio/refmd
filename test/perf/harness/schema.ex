defmodule PerfHarness.Schema do
  @moduledoc false
  # Application-agnostic, Mix-free performance metric schema, statistical
  # aggregation, and JSONL writer (designed for extraction into Rekindle).

  @type sample_stats :: %{
          n: non_neg_integer(),
          min: float(),
          p25: float(),
          p50: float(),
          p75: float(),
          p95: float(),
          max: float(),
          mean: float(),
          stddev: float(),
          iqr: float(),
          cv_pct: float()
        }

  @spec compute_stats([number()]) :: sample_stats()
  def compute_stats(samples) when is_list(samples) and samples != [] do
    sorted = samples |> Enum.map(&(&1 / 1)) |> Enum.sort()
    count = length(sorted)
    min_val = hd(sorted)
    max_val = List.last(sorted)
    p25 = quantile(sorted, count, 0.25)
    p50 = quantile(sorted, count, 0.50)
    p75 = quantile(sorted, count, 0.75)
    p95 = quantile(sorted, count, 0.95)
    mean = Enum.sum(sorted) / count

    var =
      if count > 1 do
        Enum.sum(Enum.map(sorted, fn v -> (v - mean) * (v - mean) end)) / (count - 1)
      else
        0.0
      end

    stddev = :math.sqrt(var)
    iqr = p75 - p25
    cv_pct = if mean > 0.0, do: stddev / mean * 100.0, else: 0.0

    %{
      n: count,
      min: min_val,
      p25: p25,
      p50: p50,
      p75: p75,
      p95: p95,
      max: max_val,
      mean: mean,
      stddev: stddev,
      iqr: iqr,
      cv_pct: cv_pct
    }
  end

  # Linear interpolation (Hyndman & Fan type 7, standard in NumPy/R).
  defp quantile([single], 1, _q), do: single

  defp quantile(sorted, count, q) do
    pos = (count - 1) * q
    lo = trunc(:math.floor(pos))
    hi = trunc(:math.ceil(pos))
    frac = pos - lo
    v_lo = Enum.at(sorted, lo)
    v_hi = Enum.at(sorted, hi)
    v_lo + (v_hi - v_lo) * frac
  end

  @spec build_samples(keyword()) :: map()
  def build_samples(opts) do
    samples = Keyword.fetch!(opts, :samples)
    stats = compute_stats(samples)
    unit = Keyword.get(opts, :unit, "ms")
    meta = opts |> Keyword.get(:meta, %{}) |> stringify_keys()

    %{
      "suite" => Keyword.fetch!(opts, :suite),
      "layer" => Keyword.fetch!(opts, :layer),
      "perspective" => Keyword.fetch!(opts, :perspective),
      "platform" => Keyword.fetch!(opts, :platform),
      "scenario" => Keyword.get(opts, :scenario),
      "comparable" => Keyword.get(opts, :comparable, true),
      "name" => Keyword.fetch!(opts, :name),
      "label" => Keyword.fetch!(opts, :label),
      "unit" => unit,
      "n" => stats.n,
      "min" => stats.min,
      "p50" => stats.p50,
      "p95" => stats.p95,
      "max" => stats.max,
      "mean" => stats.mean,
      "stddev" => stats.stddev,
      "iqr" => stats.iqr,
      "cv_pct" => stats.cv_pct,
      "target" => Keyword.get(opts, :target),
      "meta" => meta
    }
  end

  @spec build_scalar(keyword()) :: map()
  def build_scalar(opts) do
    val = Keyword.fetch!(opts, :value) / 1
    unit = Keyword.get(opts, :unit, "bytes")
    meta = opts |> Keyword.get(:meta, %{}) |> stringify_keys()

    %{
      "suite" => Keyword.fetch!(opts, :suite),
      "layer" => Keyword.fetch!(opts, :layer),
      "perspective" => Keyword.fetch!(opts, :perspective),
      "platform" => Keyword.fetch!(opts, :platform),
      "scenario" => Keyword.get(opts, :scenario),
      "comparable" => Keyword.get(opts, :comparable, true),
      "name" => Keyword.fetch!(opts, :name),
      "label" => Keyword.fetch!(opts, :label),
      "unit" => unit,
      "n" => 1,
      "min" => val,
      "p50" => val,
      "p95" => val,
      "max" => val,
      "mean" => val,
      "stddev" => 0.0,
      "iqr" => 0.0,
      "cv_pct" => 0.0,
      "target" => Keyword.get(opts, :target),
      "meta" => meta
    }
  end

  @spec emit_samples(keyword()) :: map()
  def emit_samples(opts) do
    record = build_samples(opts)
    maybe_log(record, Keyword.get(opts, :log_fn, &IO.puts/1))
    append_jsonl(record, Keyword.get(opts, :out_path))
    record
  end

  @spec emit_scalar(keyword()) :: map()
  def emit_scalar(opts) do
    record = build_scalar(opts)
    maybe_log(record, Keyword.get(opts, :log_fn, &IO.puts/1))
    append_jsonl(record, Keyword.get(opts, :out_path))
    record
  end

  @spec format_line(map()) :: String.t()
  def format_line(%{"n" => 1, "unit" => unit} = r) when unit != "ms" do
    "[perf] #{String.pad_trailing(r["name"], 44)} val=#{fmt_num(r["p50"])} #{unit}  (#{r["label"]})"
  end

  def format_line(r) do
    "[perf] #{String.pad_trailing(r["name"], 44)} n=#{String.pad_trailing(Integer.to_string(r["n"]), 4)} " <>
      "p50=#{fmt_num(r["p50"])} ms  p95=#{fmt_num(r["p95"])} ms  max=#{fmt_num(r["max"])} ms  " <>
      "cv=#{:erlang.float_to_binary(r["cv_pct"] / 1, decimals: 0) |> String.pad_leading(3)}%"
  end

  defp maybe_log(_record, nil), do: :ok
  defp maybe_log(record, fun) when is_function(fun, 1), do: fun.(format_line(record))

  defp append_jsonl(_record, nil), do: :ok
  defp append_jsonl(_record, ""), do: :ok

  defp append_jsonl(record, path) do
    File.write!(path, JSON.encode!(record) <> "\n", [:append])
  end

  defp fmt_num(v), do: :erlang.float_to_binary(v / 1, decimals: 2) |> String.pad_leading(9)

  defp stringify_keys(map) when is_map(map) do
    Map.new(map, fn {k, v} -> {to_string(k), v} end)
  end
end
