defmodule Mix.Tasks.Refmd.SdkParity do
  @shortdoc "Verifies host API parity across dispatch.rs, sdk/host-api.json, and all 7 SDK targets"
  @moduledoc """
  Verifies that:
    1. Every method in `sdk/host-api.json` is handled by `crates/plugins/src/dispatch.rs`.
    2. All 7 official SDK targets under `sdk/` (Rust, TypeScript, AssemblyScript, Go, Zig, C, MoonBit) expose every method in `sdk/host-api.json`.
    3. CLI plugin templates (`crates/cli/templates/plugins/`) match `examples/plugins/`.

      mix refmd.sdk_parity
  """

  use Mix.Task

  @dispatch_path "crates/plugins/src/dispatch.rs"
  @spec_path "sdk/host-api.json"
  @targets [
    {"rust", ["sdk/rust/src/host.rs"]},
    {"ts", ["sdk/ts/src/index.ts"]},
    {"as", ["sdk/ts/assembly/index.ts"]},
    {"go", ["sdk/go/refmd.go", "sdk/go/host.go"]},
    {"zig", ["sdk/zig/src/root.zig"]},
    {"moonbit", ["sdk/moonbit/src/sdk.mbt"]},
    {"c", ["sdk/c/refmd_plugin.h"]}
  ]
  @templates_dir "crates/cli/templates/plugins"
  @examples_dir "examples/plugins"

  @impl true
  def run(_args) do
    spec = @spec_path |> File.read!() |> JSON.decode!()
    methods = Enum.map(spec["methods"], & &1["name"])

    if length(Enum.uniq(methods)) != length(methods) do
      Mix.raise("duplicate method found in #{@spec_path}")
    end

    dispatch_src = File.read!(@dispatch_path)
    missing_in_host = Enum.reject(methods, &String.contains?(dispatch_src, ~s("#{&1}")))

    if missing_in_host != [] do
      Mix.raise(
        "#{@spec_path} lists methods not present in #{@dispatch_path}: " <>
          Enum.join(missing_in_host, ", ")
      )
    end

    Mix.shell().info(
      "OK   [host]: #{length(methods)}/#{length(methods)} methods present in #{@dispatch_path}"
    )

    failures =
      Enum.flat_map(@targets, fn {lang, files} ->
        combined =
          files
          |> Enum.filter(&File.exists?/1)
          |> Enum.map_join("\n", &File.read!/1)

        missing = Enum.reject(methods, &String.contains?(combined, ~s("#{&1}")))

        if missing == [] do
          Mix.shell().info(
            "OK   [#{lang}]: #{length(methods)}/#{length(methods)} host API methods covered"
          )

          []
        else
          Mix.shell().error(
            "FAIL [#{lang}]: missing #{length(missing)}/#{length(methods)} methods: " <>
              Enum.join(missing, ", ")
          )

          [{lang, missing}]
        end
      end)

    if failures != [] do
      Mix.raise("SDK host API parity check failed")
    end

    check_template_example_parity!()
  end

  defp check_template_example_parity! do
    template_files =
      Path.wildcard(Path.join(@templates_dir, "**/*"))
      |> Enum.filter(&File.regular?/1)
      |> Enum.map(&Path.relative_to(&1, @templates_dir))
      |> Enum.sort()

    drifted =
      Enum.flat_map(template_files, fn rel ->
        tpl_path = Path.join(@templates_dir, rel)
        ex_path = Path.join(@examples_dir, rel)

        cond do
          not File.exists?(ex_path) ->
            []

          File.read!(tpl_path) != File.read!(ex_path) ->
            [rel]

          true ->
            []
        end
      end)

    if drifted != [] do
      Mix.raise(
        "CLI templates (#{@templates_dir}) drifted from examples (#{@examples_dir}): " <>
          Enum.join(drifted, ", ")
      )
    end

    Mix.shell().info(
      "OK   [templates]: #{length(template_files)} files checked against #{@examples_dir}"
    )
  end
end
