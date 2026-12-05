defmodule Mix.Tasks.Refmd.WebFonts do
  @shortdoc "Builds the web client's font subsets and the server pages' fonts"

  @moduledoc """
  Copies the clients' bundled IBM Plex Sans to `priv/static/fonts` for the
  server's own pages, and builds the font subsets the web client loads on
  demand (docs/technology.md, section 3.2) into `priv/static/fonts/web`:

      mix refmd.web_fonts [--require]

  For each font of `@fonts`, downloads it and its license from a pinned
  release, checks both against their SHA-256 hashes, and keeps them in
  `_build/fonts`. The `web-fonts` program (`crates/web-api/src/web_fonts.rs`)
  then splits every font into subsets by its groups, leaving out the code
  points the bundled Latin font or an earlier font covers. Without a
  connection or a Rust toolchain it warns and leaves the web client with
  Latin text only, unless `--require` is given.

  A script is added with an entry of `@fonts`:

  - `family`: the font's family name;
  - `language`: the interface language whose messages the `interface` group
    covers, if any;
  - `source` and `license`: the cache name, pinned URL, and SHA-256 of the
    font and of its license, which is served as `license_file`;
  - `groups`: the subsets, most needed first. `interface` holds the
    characters of the language's interface messages; `symbols` everything
    below the CJK ideographs and the full-width forms; `jis-level-1` and
    `jis-level-2` the kanji of JIS X 0208 by level; `rest` all that remains.
    Groups after `interface` and `symbols` are split into subsets of 600 code
    points.
  """

  use Mix.Task

  @fonts [
    %{
      family: "Noto Sans JP",
      language: "ja",
      source: %{
        name: "NotoSansJP-Regular.otf",
        url:
          "https://github.com/notofonts/noto-cjk/raw/Sans2.004/Sans/SubsetOTF/JP/NotoSansJP-Regular.otf",
        sha256: "dff723ba59d57d136764a04b9b2d03205544f7cd785a711442d6d2d085ac5073"
      },
      license: %{
        name: "NotoSansCJK-LICENSE",
        url: "https://github.com/notofonts/noto-cjk/raw/Sans2.004/LICENSE",
        sha256: "6a73f9541c2de74158c0e7cf6b0a58ef774f5a780bf191f2d7ec9cc53efe2bf2"
      },
      license_file: "OFL.txt",
      groups: ~w(interface symbols jis-level-1 jis-level-2 rest)
    }
  ]
  @latin "crates/app/assets/fonts/IBMPlexSans-Regular.ttf"
  @locales "crates/app/locales"
  @cache "_build/fonts"
  @out "priv/static/fonts/web"

  @impl true
  def run(args) do
    {options, _, _} = OptionParser.parse(args, strict: [require: :boolean])
    copy_page_fonts()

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

  # The server's own pages use the clients' bundled face, served as
  # `/fonts/ibm-plex-sans-*.ttf` (priv/static/css/pages.css).
  @page_fonts [
    {"crates/app/assets/fonts/IBMPlexSans-Regular.ttf", "ibm-plex-sans-regular.ttf"},
    {"crates/app/assets/fonts/IBMPlexSans-SemiBold.ttf", "ibm-plex-sans-semibold.ttf"}
  ]

  defp copy_page_fonts do
    File.mkdir_p!("priv/static/fonts")

    for {source, name} <- @page_fonts do
      File.cp!(source, Path.join("priv/static/fonts", name))
    end
  end

  defp build do
    fonts =
      Enum.reduce_while(@fonts, {:ok, []}, fn font, {:ok, fonts} ->
        with {:ok, source} <- fetch(font.source),
             {:ok, license} <- fetch(font.license) do
          {:cont, {:ok, fonts ++ [plan(font, source, license)]}}
        else
          error -> {:halt, error}
        end
      end)

    with {:ok, fonts} <- fonts do
      plan = Path.join(@cache, "plan.json")
      File.write!(plan, Jason.encode!(%{latin: @latin, out: @out, fonts: fonts}))
      subset(plan)
    end
  end

  # What the program needs to know about a font that is here.
  defp plan(font, source, license) do
    %{
      family: font.family,
      language: font[:language],
      catalog: font[:language] && catalog(font.language),
      source: source,
      url: font.source.url,
      sha256: font.source.sha256,
      license: license,
      license_file: font.license_file,
      groups: font.groups
    }
  end

  # The interface's messages in `language`: its own catalog file, or the
  # catalog of every language.
  defp catalog(language) do
    own = Path.join(@locales, "#{language}.yml")
    if File.exists?(own), do: own, else: Path.join(@locales, "app.yml")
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

  defp subset(plan) do
    args =
      ~w(run --release --quiet -p refmd-web-api --features web-fonts --bin web-fonts --) ++
        ["--plan", plan]

    case System.cmd("cargo", args, stderr_to_stdout: true, into: IO.stream()) do
      {_, 0} -> :ok
      {_, status} -> {:error, "the web-fonts program exited with status #{status}"}
    end
  rescue
    error in ErlangError -> {:error, "cargo could not run: #{Exception.message(error)}"}
  end
end
