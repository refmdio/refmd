defmodule Mix.Tasks.Refmd.Extension do
  @shortdoc "Packages the RefMD Companion browser extension for Chromium and Firefox"

  @moduledoc """
  Packages `extension/` into Chromium and Firefox Manifest V3 ZIP archives
  without requiring Node.js or any external bundler:

      mix refmd.extension [--out DIR] [--version LABEL]

  When `--version` is given (for example `v0.2.0` or `v0.0.0-deadbeef`), the
  archive filenames use the label (without a leading `v`), while the packaged
  `manifest.json` version is normalized to 1-4 dot-separated integers (falling
  back to `extension/manifest.json`'s version if all components are zero).
  """

  use Mix.Task

  @source_dir "extension"
  @default_out "dist/extension"
  @assets [
    "background.js",
    "content.js",
    "origins.js",
    "popup.html",
    "popup.css",
    "popup.js",
    "icons/32x32.png",
    "icons/64x64.png",
    "icons/128x128.png"
  ]

  @impl true
  def run(args) do
    {opts, _rest, invalid} =
      OptionParser.parse(args, strict: [out: :string, version: :string])

    if invalid != [] do
      Mix.raise("unknown options: #{inspect(invalid)}")
    end

    out_dir = Keyword.get(opts, :out, @default_out)
    label = Keyword.get(opts, :version)

    for path <- package!(out_dir, label) do
      IO.puts(path)
    end
  end

  @doc """
  Builds both Chromium and Firefox ZIP archives in `out_dir` from `source_dir`
  after validating Manifest V3 invariants and script hygiene, returning their paths.
  """
  @spec package!(String.t(), String.t() | nil, String.t()) :: [String.t()]
  def package!(out_dir \\ @default_out, label \\ nil, source_dir \\ @source_dir) do
    File.mkdir_p!(out_dir)

    base_manifest =
      source_dir
      |> Path.join("manifest.json")
      |> File.read!()
      |> JSON.decode!()

    validate_source!(source_dir, base_manifest)

    {manifest_version, file_tag} = resolve_version(base_manifest["version"], label)

    chromium_manifest = Map.put(base_manifest, "version", manifest_version)

    firefox_manifest =
      base_manifest
      |> Map.put("version", manifest_version)
      |> Map.put("background", %{"scripts" => ["background.js"], "type" => "module"})
      |> Map.put("browser_specific_settings", %{
        "gecko" => %{
          "id" => "companion@refmd.io",
          "strict_min_version" => "140.0",
          "data_collection_permissions" => %{"required" => ["none"]}
        }
      })

    chromium_zip = Path.join(out_dir, "refmd-extension-chromium-#{file_tag}.zip")
    firefox_zip = Path.join(out_dir, "refmd-extension-firefox-#{file_tag}.zip")

    write_archive!(chromium_zip, chromium_manifest, source_dir)
    write_archive!(firefox_zip, firefox_manifest, source_dir)

    [chromium_zip, firefox_zip]
  end

  defp validate_source!(source_dir, manifest) do
    unless manifest["manifest_version"] == 3 do
      Mix.raise("extension manifest_version must be 3")
    end

    unless is_binary(manifest["name"]) and manifest["name"] != "" do
      Mix.raise("extension name must be non-empty")
    end

    unless is_binary(manifest["version"]) and
             Regex.match?(~r/^\d+(\.\d+){0,3}$/, manifest["version"]) do
      Mix.raise("invalid extension version: #{inspect(manifest["version"])}")
    end

    referenced_files =
      Map.values(manifest["icons"] || %{}) ++
        Map.values(get_in(manifest, ["action", "default_icon"]) || %{}) ++
        [
          get_in(manifest, ["action", "default_popup"]),
          get_in(manifest, ["background", "service_worker"])
        ] ++
        Enum.flat_map(manifest["content_scripts"] || [], &(&1["js"] || []))

    for rel <- Enum.uniq(Enum.reject(referenced_files, &is_nil/1) ++ @assets) do
      path = Path.join(source_dir, rel)

      unless File.regular?(path) and File.stat!(path).size > 0 do
        Mix.raise("missing or empty extension asset: #{path}")
      end

      if String.ends_with?(rel, ".js") do
        source = File.read!(path)

        if source =~ ~r/\beval\s*\(/ or source =~ ~r/\bnew\s+Function\s*\(/ do
          Mix.raise("forbidden dynamic code evaluation in #{path}")
        end
      end
    end
  end

  defp resolve_version(default_version, nil), do: {default_version, default_version}
  defp resolve_version(default_version, ""), do: {default_version, default_version}

  defp resolve_version(default_version, label) when is_binary(label) do
    raw = String.trim_leading(label, "v")

    manifest_version =
      case Regex.run(~r/^(\d+(?:\.\d+){0,3})/, raw) do
        [_, candidate] ->
          parts = candidate |> String.split(".") |> Enum.map(&String.to_integer/1)
          if Enum.any?(parts, &(&1 > 0)), do: candidate, else: default_version

        _ ->
          default_version
      end

    {manifest_version, raw}
  end

  defp write_archive!(zip_path, manifest, source_dir) do
    manifest_bytes = IO.iodata_to_binary([JSON.encode!(manifest), "\n"])

    entries =
      [{~c"manifest.json", manifest_bytes}] ++
        Enum.map(@assets, fn rel ->
          {String.to_charlist(rel), File.read!(Path.join(source_dir, rel))}
        end)

    case :zip.create(String.to_charlist(zip_path), entries) do
      {:ok, _} -> :ok
      {:error, reason} -> raise "failed to create #{zip_path}: #{inspect(reason)}"
    end
  end
end
