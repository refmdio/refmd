defmodule Mix.Tasks.Refmd.WebFonts do
  @shortdoc "Builds the font subsets the web client loads on demand"

  @moduledoc """
  Builds the font subsets the web client loads on demand (docs/technology.md,
  section 3.2) into `priv/static/fonts/web`:

      mix refmd.web_fonts [--require]

  Downloads Noto Sans JP from a pinned Noto CJK release and its license,
  checks both against their SHA-256 hashes, keeps them in `_build/fonts`, and
  splits the font into subsets with the `web-fonts` program
  (`crates/web-api/src/web_fonts.rs`). Without a connection or a Rust
  toolchain it warns and leaves the web client with Latin text only, unless
  `--require` is given.
  """

  use Mix.Task

  @source %{
    name: "NotoSansJP-Regular.otf",
    url:
      "https://github.com/notofonts/noto-cjk/raw/Sans2.004/Sans/SubsetOTF/JP/NotoSansJP-Regular.otf",
    sha256: "dff723ba59d57d136764a04b9b2d03205544f7cd785a711442d6d2d085ac5073"
  }
  @license %{
    name: "LICENSE",
    url: "https://github.com/notofonts/noto-cjk/raw/Sans2.004/LICENSE",
    sha256: "6a73f9541c2de74158c0e7cf6b0a58ef774f5a780bf191f2d7ec9cc53efe2bf2"
  }
  @cache "_build/fonts"
  @out "priv/static/fonts/web"

  @impl true
  def run(args) do
    {options, _, _} = OptionParser.parse(args, strict: [require: :boolean])

    case build() do
      :ok ->
        :ok

      {:error, reason} ->
        if options[:require] do
          Mix.raise("The web client's fonts were not built: #{reason}")
        else
          Mix.shell().error(
            "warning: the web client's fonts were not built (#{reason}); it shows Latin text only"
          )
        end
    end
  end

  defp build do
    with {:ok, source} <- fetch(@source),
         {:ok, license} <- fetch(@license) do
      subset(source, license)
    end
  end

  # The cached file of `item`, downloaded first if needed; its hash is
  # checked either way.
  defp fetch(item) do
    path = Path.join(@cache, item.name)

    with :ok <- download(item.url, path),
         {:ok, data} <- File.read(path) do
      digest = :crypto.hash(:sha256, data) |> Base.encode16(case: :lower)

      if digest == item.sha256 do
        {:ok, path}
      else
        File.rm(path)
        {:error, "#{item.name} has SHA-256 #{digest}, not #{item.sha256}"}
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

  defp subset(source, license) do
    args =
      ~w(run --release --quiet -p refmd-web-api --features web-fonts --bin web-fonts --) ++
        [
          "--source",
          source,
          "--latin",
          "crates/app/assets/fonts/IBMPlexSans-Regular.ttf",
          "--catalog",
          "crates/app/locales/app.yml",
          "--license",
          license,
          "--source-url",
          @source.url,
          "--source-sha256",
          @source.sha256,
          "--out",
          @out
        ]

    case System.cmd("cargo", args, stderr_to_stdout: true, into: IO.stream()) do
      {_, 0} -> :ok
      {_, status} -> {:error, "the web-fonts program exited with status #{status}"}
    end
  rescue
    error in ErlangError -> {:error, "cargo could not run: #{Exception.message(error)}"}
  end
end
