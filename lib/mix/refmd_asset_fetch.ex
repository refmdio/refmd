defmodule Mix.Refmd.AssetFetch do
  @moduledoc """
  Shared HTTPS asset downloader and `--require` task runner for RefMD Mix
  build tasks (`refmd.web_fonts`, `refmd.web_plugins`, `refmd.nvim_assets`).
  """

  @doc """
  Runs `fun.()` with standard `--require` handling: raises with
  `required_prefix` when `--require` is passed, otherwise prints a warning
  with `warning_prefix` and `fallback_note`.
  """
  def run_with_require(args, required_prefix, warning_prefix, fallback_note, fun) do
    {options, _, _} = OptionParser.parse(args, strict: [require: :boolean])

    case fun.() do
      :ok ->
        :ok

      {:error, reason} ->
        if options[:require] do
          Mix.raise("#{required_prefix}: #{reason}")
        else
          Mix.shell().error("warning: #{warning_prefix} (#{reason}); #{fallback_note}")
        end
    end
  end

  @doc """
  Ensures `asset` (`%{name, url, sha256}`) is cached under `cache_dir` and
  matches its expected SHA-256 hex digest. Returns `{:ok, path, bytes}`.
  """
  def fetch(cache_dir, %{name: name, url: url, sha256: expected_sha256}) do
    path = Path.join(cache_dir, name)

    with :ok <- download(url, path),
         {:ok, data} <- File.read(path) do
      digest = :crypto.hash(:sha256, data) |> Base.encode16(case: :lower)

      if digest == expected_sha256 do
        {:ok, path, data}
      else
        File.rm(path)
        {:error, "#{name} has SHA-256 #{digest}, not #{expected_sha256}"}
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
