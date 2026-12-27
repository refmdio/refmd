defmodule Refmd.MixProject do
  use Mix.Project

  def project do
    [
      app: :refmd,
      version: "0.1.0",
      elixir: "~> 1.18",
      description:
        "End-to-end encrypted, local-first, decentralized collaborative Markdown workspace with post-quantum cryptography.",
      source_url: "https://github.com/refmdio/refmd",
      homepage_url: "https://refmd.io",
      package: package(),
      docs: docs(),
      elixirc_paths: elixirc_paths(Mix.env()),
      test_coverage: test_coverage(),
      start_permanent: Mix.env() == :prod,
      aliases: aliases(),
      deps: deps(),
      listeners: [Phoenix.CodeReloader],
      consolidate_protocols: Mix.env() != :dev
    ]
  end

  # Configuration for the OTP application.
  #
  # Type `mix help compile.app` for more information.
  def application do
    [
      mod: {Refmd.Application, []},
      extra_applications: [:logger, :runtime_tools]
    ]
  end

  def cli do
    [
      preferred_envs: [precommit: :test, "refmd.perf": :test, "refmd.coverage": :test]
    ]
  end

  # Specifies which paths to compile per environment.
  defp elixirc_paths(:dev), do: ["lib"]
  defp elixirc_paths(:test), do: ["lib", "test/support", "test/perf"]
  defp elixirc_paths(_), do: ["lib"]

  defp test_coverage do
    [
      ignore_modules: [
        ~r/^PerfHarness\./,
        ~r/^Refmd\.Perf\./,
        ~r/^Mix\./,
        Refmd.Protocol,
        Refmd.Renderer,
        Refmd.Release
      ]
    ]
  end

  # Specifies your project dependencies.
  #
  # Type `mix help deps` for examples and options.
  defp deps do
    [
      {:rekindle, "~> 0.1.19"},
      {:assent, "~> 0.4"},
      {:argon2_elixir, "~> 5.0"},
      {:wax_, "~> 0.7.2"},
      {:attesto_phoenix, "~> 6.1"},
      {:oban, "~> 2.24"},
      {:hammer, "~> 7.6"},
      {:phoenix, "~> 1.8.19"},
      {:phoenix_ecto, "~> 4.7"},
      {:ecto_sql, "~> 3.15"},
      {:postgrex, ">= 0.0.0"},
      {:phoenix_html, "~> 4.4"},
      {:phoenix_live_reload, "~> 1.7", only: :dev},
      {:phoenix_live_view, "~> 1.2.18"},
      {:phoenix_live_dashboard, "~> 0.9", runtime: Mix.env() == :dev},
      {:swoosh, "~> 1.32"},
      {:gen_smtp, "~> 1.3"},
      {:req, "~> 0.7"},
      {:telemetry_metrics, "~> 1.2"},
      {:telemetry_poller, "~> 1.3"},
      {:gettext, "~> 1.1"},
      {:dns_cluster, "~> 0.3"},
      {:bandit, "~> 1.16"},
      {:rustler, "~> 0.38.0", runtime: false},
      {:playwright, "~> 1.66", hex: :playwright_ex, only: :test, runtime: false},
      {:stream_data, "~> 1.4", only: :test},
      {:mix_audit, "~> 2.1", only: [:dev, :test], runtime: false},
      {:ex_doc, "~> 0.40", only: :dev, runtime: false}
    ]
  end

  defp package do
    [
      licenses: ["Apache-2.0", "MIT"],
      links: %{
        "Documentation" => "https://refmd.hexdocs.pm",
        "GitHub" => "https://github.com/refmdio/refmd",
        "Homepage" => "https://refmd.io"
      },
      files:
        ~w(lib Cargo.toml Cargo.lock crates/protocol crates/markdown test/perf/support native/refmd_nif native/refmd_renderer priv/gettext priv/repo mix.exs README.md LICENSE-APACHE LICENSE-MIT docs)
    ]
  end

  defp docs do
    [
      name: "RefMD",
      main: "readme",
      logo: "priv/static/images/icon-192.png",
      source_url: "https://github.com/refmdio/refmd",
      homepage_url: "https://refmd.io",
      extras: [
        "README.md": [title: "Overview"],
        "docs/requirements.md": [title: "Requirements"],
        "docs/technology.md": [title: "Technology"],
        "docs/accessibility.md": [title: "Accessibility"],
        "docs/security/threat-model.md": [title: "Threat Model"],
        "docs/security/authorization.md": [title: "Authorization"],
        "docs/crypto/algorithms.md": [title: "Cryptographic Algorithms"],
        "docs/crypto/key-hierarchy.md": [title: "Key Hierarchy"],
        "docs/crypto/wire-format.md": [title: "Wire Format"],
        "docs/sync.md": [title: "Synchronization"],
        "docs/storage.md": [title: "Local Storage"],
        "docs/git-sync.md": [title: "Git Synchronization"],
        "docs/cli.md": [title: "Command-Line Client"],
        "docs/mcp.md": [title: "Model Context Protocol Server"],
        "docs/plugins.md": [title: "Plugins"],
        "docs/themes.md": [title: "Themes"],
        "docs/operations.md": [title: "Operating a Server"],
        "docs/release.md": [title: "Releases"]
      ],
      groups_for_extras: [
        Overview: [
          "README.md",
          "docs/requirements.md",
          "docs/technology.md",
          "docs/accessibility.md"
        ],
        "Security & Cryptography": [
          "docs/security/threat-model.md",
          "docs/security/authorization.md",
          "docs/crypto/algorithms.md",
          "docs/crypto/key-hierarchy.md",
          "docs/crypto/wire-format.md"
        ],
        Architecture: [
          "docs/sync.md",
          "docs/storage.md",
          "docs/git-sync.md"
        ],
        "Clients & Automation": [
          "docs/cli.md",
          "docs/mcp.md"
        ],
        Extensibility: [
          "docs/plugins.md",
          "docs/themes.md"
        ],
        Operations: [
          "docs/operations.md",
          "docs/release.md"
        ]
      ]
    ]
  end

  # Aliases are shortcuts or tasks specific to the current project.
  # For example, to install project dependencies and perform other setup tasks, run:
  #
  #     $ mix setup
  #
  # See the documentation for `Mix` for more info on aliases.
  defp aliases do
    [
      setup: ["deps.get", "ecto.setup", "assets.setup", "assets.build"],
      "ecto.setup": ["ecto.create", "ecto.migrate"],
      "ecto.reset": ["ecto.drop", "ecto.setup"],
      test: ["ecto.create --quiet", "ecto.migrate --quiet", "test"],
      "assets.setup": ["rekindle.setup"],
      "assets.build": [
        "compile",
        "refmd.web_fonts",
        "refmd.web_plugins",
        "refmd.nvim_assets",
        "rekindle.build web"
      ],
      "assets.deploy": [
        "refmd.web_fonts --require",
        "refmd.web_plugins --require",
        "refmd.nvim_assets --require",
        "rekindle.build web --release",
        "phx.digest"
      ],
      precommit: [
        "compile --warnings-as-errors",
        "deps.unlock --unused",
        "format",
        "test",
        "rekindle.check"
      ]
    ]
  end
end
