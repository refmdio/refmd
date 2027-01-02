defmodule Mix.Tasks.Refmd.WebFonts do
  @shortdoc "Builds the web client's font subsets and the server pages' fonts"

  @moduledoc """
  Copies the clients' bundled IBM Plex Sans to `priv/static/fonts` for the
  server's own pages, and builds the font subsets the web client loads on
  demand (docs/technology.md, section 3.2) into `priv/static/fonts/web`:

      mix refmd.web_fonts [--require]

  For each font of `@fonts`, downloads it and its license from a pinned
  release, checks both against their SHA-256 hashes, and keeps them in
  `_build/fonts`. The `web-fonts` program (`crates/model/src/bin/web_fonts.rs`)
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

  @cjk_license %{
    name: "NotoSansCJK-LICENSE",
    url: "https://github.com/notofonts/noto-cjk/raw/Sans2.004/LICENSE",
    sha256: "6a73f9541c2de74158c0e7cf6b0a58ef774f5a780bf191f2d7ec9cc53efe2bf2"
  }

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
      license: @cjk_license,
      license_file: "OFL.txt",
      groups: ~w(interface symbols jis-level-1 jis-level-2 rest)
    },
    %{
      family: "Noto Sans SC",
      language: "zh-CN",
      source: %{
        name: "NotoSansSC-Regular.otf",
        url:
          "https://github.com/notofonts/noto-cjk/raw/Sans2.004/Sans/SubsetOTF/SC/NotoSansSC-Regular.otf",
        sha256: "faa6c9df652116dde789d351359f3d7e5d2285a2b2a1f04a2d7244df706d5ea9"
      },
      license: @cjk_license,
      license_file: "OFL.txt",
      groups: ~w(interface symbols rest)
    },
    %{
      family: "Noto Sans KR",
      language: "ko",
      source: %{
        name: "NotoSansKR-Regular.otf",
        url:
          "https://github.com/notofonts/noto-cjk/raw/Sans2.004/Sans/SubsetOTF/KR/NotoSansKR-Regular.otf",
        sha256: "69975a0ac8472717870aefeab0a4d52739308d90856b9955313b2ad5e0148d68"
      },
      license: @cjk_license,
      license_file: "OFL.txt",
      groups: ~w(interface symbols rest)
    }
  ]
  @latin "crates/app/assets/fonts/IBMPlexSans-Regular.ttf"
  @locales "crates/app/locales"
  @cache "_build/fonts"
  @out "priv/static/fonts/web"

  @impl true
  def run(args) do
    copy_page_fonts()

    Mix.Refmd.AssetFetch.run_with_require(
      args,
      "The web client's fonts were not built",
      "the web client's fonts were not built",
      "it shows Latin text only",
      &build/0
    )

    System.put_env("REFMD_WEB_FONTS", Path.expand(@out))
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
        with {:ok, source, _} <- Mix.Refmd.AssetFetch.fetch(@cache, font.source),
             {:ok, license, _} <- Mix.Refmd.AssetFetch.fetch(@cache, font.license) do
          {:cont, {:ok, fonts ++ [plan(font, source, license)]}}
        else
          error -> {:halt, error}
        end
      end)

    with {:ok, fonts} <- fonts do
      plan = Path.join(@cache, "plan.json")
      File.write!(plan, JSON.encode!(%{latin: @latin, out: @out, fonts: fonts}))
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

  defp subset(plan) do
    args =
      ~w(run --release --quiet -p refmd-model --features web-fonts --bin web-fonts --) ++
        ["--plan", plan]

    case System.cmd("cargo", args, stderr_to_stdout: true, into: IO.stream()) do
      {_, 0} -> :ok
      {_, status} -> {:error, "the web-fonts program exited with status #{status}"}
    end
  rescue
    error in ErlangError -> {:error, "cargo could not run: #{Exception.message(error)}"}
  end
end
