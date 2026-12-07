defmodule Mix.Tasks.Refmd.NvimAssets do
  @shortdoc "Fetches the pinned nvim-wasm binary and minimal runtime for Neovim mode"

  @moduledoc """
  Downloads the pinned `nvim-wasm` WASI binary (`nvim-opt.wasm`) and minimal
  headless runtime archive (`nvim-runtime-min.tar.gz`) from GitHub Releases,
  verifies their SHA-256 digests, caches them in `_build/nvim`, and writes
  them (plus a `.gz` copy of the wasm and `manifest.json`) into
  `priv/static/nvim`:

      mix refmd.nvim_assets [--require]

  Without network access it warns and leaves Neovim mode unavailable on the
  web client, unless `--require` is given.
  """

  use Mix.Task

  @version "v0.1.0"
  @repo_url "https://github.com/MuNeNiCK/nvim-wasm"
  @assets [
    %{
      name: "nvim-opt.wasm",
      url: "#{@repo_url}/releases/download/#{@version}/nvim-opt.wasm",
      sha256: "5151d96fae6e5302f4bb41c174a82f2c83f1ae047f3110196d663dcb997aff3d",
      gzip: true
    },
    %{
      name: "nvim-runtime-min.tar.gz",
      url: "#{@repo_url}/releases/download/#{@version}/nvim-runtime-min.tar.gz",
      sha256: "cf1275f1e103905f924a0be91c55455877c78ec9008f7896b68011ff9ae44ea9",
      gzip: false
    }
  ]

  @cache "_build/nvim/#{@version}"
  @out "priv/static/nvim"

  @impl true
  def run(args) do
    {options, _, _} = OptionParser.parse(args, strict: [require: :boolean])

    case build() do
      :ok ->
        :ok

      {:error, reason} ->
        if options[:require] do
          Mix.raise("The Neovim WASI assets were not fetched: #{reason}")
        else
          Mix.shell().error(
            "warning: the Neovim WASI assets were not fetched (#{reason}); Neovim mode will be unavailable"
          )
        end
    end
  end

  defp build do
    File.mkdir_p!(@out)

    Enum.reduce_while(@assets, :ok, fn asset, :ok ->
      case fetch(asset) do
        {:ok, cached_path, data} ->
          dest = Path.join(@out, asset.name)
          File.cp!(cached_path, dest)

          if asset.gzip do
            File.write!(dest <> ".gz", :zlib.gzip(data))
          end

          {:cont, :ok}

        {:error, reason} ->
          {:halt, {:error, reason}}
      end
    end)
    |> case do
      :ok ->
        write_manifest()
        :ok

      error ->
        error
    end
  end

  defp write_manifest do
    manifest = %{
      "version" => @version,
      "source" => @repo_url,
      "licenses" => %{
        "nvim_wasm" => "MIT",
        "neovim" => "Apache-2.0 AND Vim",
        "unibilium" => "LGPL-3.0-or-later"
      },
      "assets" =>
        Map.new(@assets, fn asset ->
          {asset.name, %{"path" => "/nvim/#{asset.name}", "sha256" => asset.sha256}}
        end)
    }

    File.write!(Path.join(@out, "manifest.json"), JSON.encode!(manifest))
  end

  defp fetch(asset) do
    path = Path.join(@cache, asset.name)

    with :ok <- download(asset.url, path),
         {:ok, data} <- File.read(path) do
      digest = :crypto.hash(:sha256, data) |> Base.encode16(case: :lower)

      if digest == asset.sha256 do
        {:ok, path, data}
      else
        File.rm(path)
        {:error, "#{asset.name} has SHA-256 #{digest}, not #{asset.sha256}"}
      end
    end
  end

  defp download(url, path) do
    if File.exists?(path) do
      :ok
    else
      Mix.shell().info("Downloading #{url}")
      File.mkdir_p!(Path.dirname(path))
      {:ok, _} = Application.ensure_all_started([:inets, :ssl])

      ssl = [
        verify: :verify_peer,
        cacerts: :public_key.cacerts_get(),
        customize_hostname_check: [match_fun: :public_key.pkix_verify_hostname_match_fun(:https)]
      ]

      case :httpc.request(:get, {String.to_charlist(url), []}, [ssl: ssl, timeout: 120_000],
             body_format: :binary
           ) do
        {:ok, {{_, 200, _}, _, body}} ->
          File.write!(path <> ".part", body)
          File.rename!(path <> ".part", path)

        {:ok, {{_, status, _}, _, _}} ->
          {:error, "#{url} answered #{status}"}

        {:error, reason} ->
          {:error, "#{url}: #{inspect(reason)}"}
      end
    end
  end
end
