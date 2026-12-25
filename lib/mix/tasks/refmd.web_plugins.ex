defmodule Mix.Tasks.Refmd.WebPlugins do
  @shortdoc "Publishes the official plugins the web client runs"

  @moduledoc """
  Publishes the official plugins the web client runs (docs/plugins.md,
  section 7) into `priv/static/plugins/web`:

      mix refmd.web_plugins [--require]

  Builds them from `plugins/` for wasm32-wasip1 (Micro-WASI), names each module
  by the first half of its SHA-384 hash beside a gzip copy, and writes
  `manifest.json` with each plugin's identifier, file, hash, size, the
  manifest from the module's `refmd-plugin` section, and the templates and
  stylesheet of its views from `refmd-templates` and `refmd-style`, so that
  the client knows the plugins' contributions before it downloads them. The client embeds the
  manifest at build time. When the plugins can't be built it warns and leaves
  diagrams and formulas unrendered, unless `--require` is given.
  """

  use Mix.Task

  @packages [
    "refmd-plugin-mermaid",
    "refmd-plugin-math",
    "refmd-plugin-converter",
    "refmd-plugin-journal",
    "refmd-plugin-pdf",
    "refmd-plugin-slides",
    "refmd-plugin-bases",
    "refmd-plugin-canvas"
  ]
  @built "plugins/target/wasm32-wasip1/release"
  @out "priv/static/plugins/web"

  @impl true
  def run(args) do
    Mix.Refmd.AssetFetch.run_with_require(
      args,
      "The official plugins were not published",
      "the official plugins were not published",
      "the web client renders no diagrams or formulas",
      &publish/0
    )

    System.put_env("REFMD_WEB_PLUGINS", Path.expand(@out))
  end

  defp publish do
    if prebuilt_ready?() do
      Mix.Tasks.Refmd.OptimizeWeb.compress_directory!(@out)
      :ok
    else
      with :ok <- build(),
           {:ok, entries} <- entries() do
        File.mkdir_p!(@out)
        brotli = System.find_executable("brotli")

        files =
          Enum.flat_map(entries, fn {entry, module} ->
            wasm_path = Path.join(@out, entry.file)
            File.write!(wasm_path, module)
            File.write!(wasm_path <> ".gz", Mix.Tasks.Refmd.OptimizeWeb.gzip_best(module))

            case Mix.Tasks.Refmd.OptimizeWeb.write_brotli_sidecar(wasm_path, brotli) do
              {:ok, br_path} -> [entry.file, entry.file <> ".gz", Path.basename(br_path)]
              :skipped -> [entry.file, entry.file <> ".gz"]
            end
          end)

        manifest = %{plugins: Enum.map(entries, fn {entry, _} -> entry end)}
        File.write!(Path.join(@out, "manifest.json"), JSON.encode!(manifest))

        for name <- File.ls!(@out), name not in ["manifest.json" | files] do
          File.rm!(Path.join(@out, name))
        end

        :ok
      end
    end
  end

  defp prebuilt_ready? do
    System.get_env("REFMD_PREBUILT_PLUGINS") == "1" and
      case File.read(Path.join(@out, "manifest.json")) do
        {:ok, json} ->
          case JSON.decode(json) do
            {:ok, %{"plugins" => plugins}} when is_list(plugins) ->
              length(plugins) == length(@packages) and
                Enum.all?(plugins, fn %{"file" => file} ->
                  File.regular?(Path.join(@out, file))
                end)

            _ ->
              false
          end

        _ ->
          false
      end
  end

  defp build do
    args =
      ~w(build --release --quiet --target wasm32-wasip1) ++
        Enum.flat_map(@packages, &["-p", &1])

    case System.cmd("cargo", args, cd: "plugins", stderr_to_stdout: true, into: IO.stream()) do
      {_, 0} -> :ok
      {_, status} -> {:error, "cargo exited with status #{status}"}
    end
  rescue
    error in ErlangError -> {:error, "cargo could not run: #{Exception.message(error)}"}
  end

  defp entries do
    Enum.reduce_while(@packages, {:ok, []}, fn package, {:ok, entries} ->
      path = Path.join(@built, String.replace(package, "-", "_") <> ".wasm")

      with {:ok, module} <- File.read(path),
           {:ok, sections} <- sections_of(module),
           {:ok, json} <- Map.fetch(sections, "refmd-plugin") |> found(:no_manifest),
           {:ok, manifest} <- JSON.decode(json),
           {:ok, templates} <- JSON.decode(Map.get(sections, "refmd-templates", "{}")),
           {:ok, locales} <- JSON.decode(Map.get(sections, "refmd-locales", "{}")) do
        manifest = merge_locales(manifest, locales)
        digest = :crypto.hash(:sha384, module)
        hex = Base.encode16(digest, case: :lower)

        entry = %{
          id: manifest["id"],
          file: binary_part(hex, 0, 32) <> ".wasm",
          sha384: hex,
          size: byte_size(module),
          manifest: manifest,
          templates: templates,
          style: Map.get(sections, "refmd-style")
        }

        {:cont, {:ok, entries ++ [{entry, module}]}}
      else
        {:error, reason} -> {:halt, {:error, "#{path}: #{inspect(reason)}"}}
      end
    end)
  end

  defp merge_locales(manifest, locales) when map_size(locales) == 0, do: manifest

  defp merge_locales(manifest, locales) when is_map(locales) do
    existing = Map.get(manifest, "messages", %{})

    merged =
      Enum.reduce(locales, existing, fn {lang, texts}, acc ->
        if is_map(texts) do
          Map.update(acc, lang, texts, &Map.merge(&1, texts))
        else
          acc
        end
      end)

    Map.put(manifest, "messages", merged)
  end

  defp found(:error, reason), do: {:error, reason}
  defp found({:ok, value}, _reason), do: {:ok, value}

  # The module's custom sections, by name.
  defp sections_of(<<"\0asm", _version::binary-size(4), sections::binary>>),
    do: {:ok, custom_sections(sections, %{})}

  defp sections_of(_module), do: {:error, :not_a_module}

  defp custom_sections(<<>>, found), do: found

  defp custom_sections(<<id, rest::binary>>, found) do
    {size, rest} = leb128(rest)
    <<contents::binary-size(^size), rest::binary>> = rest

    found =
      if id == 0 do
        {length, named} = leb128(contents)
        <<name::binary-size(^length), data::binary>> = named
        Map.put(found, name, data)
      else
        found
      end

    custom_sections(rest, found)
  end

  defp leb128(binary, shift \\ 0, value \\ 0)

  defp leb128(<<1::1, bits::7, rest::binary>>, shift, value),
    do: leb128(rest, shift + 7, value + Bitwise.bsl(bits, shift))

  defp leb128(<<0::1, bits::7, rest::binary>>, shift, value),
    do: {value + Bitwise.bsl(bits, shift), rest}
end
