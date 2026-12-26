defmodule PerfHarness.Bundles do
  @moduledoc false
  # Application-agnostic, Mix-free static asset bundle size auditor.

  alias PerfHarness.Schema

  @spec measure_directory(String.t(), keyword()) :: map() | :missing
  def measure_directory(dir, opts) do
    if File.dir?(dir) do
      exclude_substrings = Keyword.get(opts, :exclude_substrings, [])
      include_exts = Keyword.get(opts, :include_exts, nil)

      files =
        Path.wildcard(Path.join(dir, "**/*"))
        |> Enum.filter(&File.regular?/1)
        |> Enum.reject(fn path ->
          String.ends_with?(path, ".gz") or String.ends_with?(path, ".br") or
            String.ends_with?(path, ".map") or String.ends_with?(path, ".d.ts") or
            Regex.match?(~r/-[0-9a-f]{32}\.[^\/]+$/, path) or
            Enum.any?(exclude_substrings, &String.contains?(path, &1))
        end)
        |> Enum.filter(fn path ->
          is_nil(include_exts) or Enum.any?(include_exts, &String.ends_with?(path, &1))
        end)

      {raw_total, gz_total} =
        Enum.reduce(files, {0, 0}, fn path, {r_acc, g_acc} ->
          raw = File.read!(path)
          gz_path = path <> ".gz"

          gz_size =
            if File.exists?(gz_path),
              do: File.stat!(gz_path).size,
              else: byte_size(:zlib.gzip(raw))

          {r_acc + byte_size(raw), g_acc + gz_size}
        end)

      Schema.emit_scalar(
        suite: Keyword.get(opts, :suite, "web"),
        layer: Keyword.get(opts, :layer, "L3_e2e"),
        perspective: Keyword.get(opts, :perspective, "invariant"),
        platform: Keyword.get(opts, :platform, "web"),
        scenario: Keyword.get(opts, :scenario),
        comparable: Keyword.get(opts, :comparable, false),
        name: Keyword.fetch!(opts, :name),
        label: Keyword.fetch!(opts, :label),
        unit: "bytes",
        value: gz_total,
        target: Keyword.get(opts, :target_bytes),
        out_path: Keyword.get(opts, :out_path),
        meta: %{
          raw_bytes: raw_total,
          raw_mib: Float.round(raw_total / 1_048_576, 2),
          gz_mib: Float.round(gz_total / 1_048_576, 2),
          files: length(files)
        }
      )
    else
      :missing
    end
  end

  @doc """
  Writes `.gz` sidecar files alongside every uncompressed asset in `dir`
  (used inside gitignored perf output dirs so `Plug.Static` serves real
  `Content-Encoding: gzip` without dirtying tracked `priv/static/`).
  """
  @spec pre_gzip_directory!(String.t()) :: :ok
  def pre_gzip_directory!(dir) do
    Path.wildcard(Path.join(dir, "**/*"))
    |> Enum.filter(&File.regular?/1)
    |> Enum.filter(fn p ->
      Enum.any?(~w(.wasm .js .css .html .json .svg), &String.ends_with?(p, &1))
    end)
    |> Enum.each(fn path ->
      gz_path = path <> ".gz"
      br_path = path <> ".br"

      needs_gz? =
        Path.basename(path) == "entry.js" or
          not File.exists?(gz_path) or
          File.stat!(gz_path, time: :posix).mtime <= File.stat!(path, time: :posix).mtime

      if needs_gz? do
        _ = File.rm(br_path)
        File.write!(gz_path, :zlib.gzip(File.read!(path)))
      end
    end)

    :ok
  end
end
