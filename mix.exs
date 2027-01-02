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
        "docs/README.md": [title: "Documentation", filename: "documentation"],
        "docs/getting-started/quickstart.md": [title: "Quickstart"],
        "docs/getting-started/devices-and-recovery.md": [title: "Devices & Recovery"],
        "docs/getting-started/clients.md": [title: "Clients"],
        "docs/guides/writing-and-search.md": [title: "Writing & Search"],
        "docs/guides/sharing-and-collaboration.md": [title: "Sharing & Collaboration"],
        "docs/guides/publishing.md": [title: "Publishing"],
        "docs/guides/plugins-and-themes.md": [title: "Plugins & Themes"],
        "docs/guides/git-sync.md": [title: "Git Sync"],
        "docs/guides/cli.md": [title: "Command-Line Client"],
        "docs/guides/ai-agents.md": [title: "AI Agents (MCP)"],
        "docs/self-hosting/install.md": [title: "Install with Docker Compose"],
        "docs/self-hosting/configuration.md": [title: "Configuration"],
        "docs/self-hosting/storage-and-scaling.md": [title: "Storage & Scaling"],
        "docs/self-hosting/federation.md": [title: "Federation"],
        "docs/self-hosting/backup-and-upgrade.md": [title: "Backup & Upgrade"],
        "docs/self-hosting/releases.md": [title: "Releases"],
        "docs/developers/plugin-quickstart.md": [title: "Plugin Quickstart"],
        "docs/developers/plugin-api.md": [title: "Plugin API Reference"],
        "docs/developers/themes.md": [title: "Themes"],
        "docs/architecture/overview.md": [title: "Architecture Overview"],
        "docs/architecture/requirements.md": [title: "Requirements"],
        "docs/architecture/sync-protocol.md": [title: "Sync Protocol"],
        "docs/architecture/local-storage.md": [title: "Local Storage"],
        "docs/architecture/accessibility.md": [title: "Accessibility"],
        "docs/architecture/security/threat-model.md": [title: "Threat Model"],
        "docs/architecture/security/authorization.md": [title: "Authorization"],
        "docs/architecture/crypto/algorithms.md": [title: "Cryptographic Algorithms"],
        "docs/architecture/crypto/key-hierarchy.md": [title: "Key Hierarchy"],
        "docs/architecture/crypto/wire-format.md": [title: "Wire Format"]
      ],
      groups_for_extras: [
        "Getting Started": [
          "README.md",
          "docs/README.md",
          "docs/getting-started/quickstart.md",
          "docs/getting-started/devices-and-recovery.md",
          "docs/getting-started/clients.md"
        ],
        "User Guides": [
          "docs/guides/writing-and-search.md",
          "docs/guides/sharing-and-collaboration.md",
          "docs/guides/publishing.md",
          "docs/guides/plugins-and-themes.md",
          "docs/guides/git-sync.md",
          "docs/guides/cli.md",
          "docs/guides/ai-agents.md"
        ],
        "Self-Hosting": [
          "docs/self-hosting/install.md",
          "docs/self-hosting/configuration.md",
          "docs/self-hosting/storage-and-scaling.md",
          "docs/self-hosting/federation.md",
          "docs/self-hosting/backup-and-upgrade.md",
          "docs/self-hosting/releases.md"
        ],
        Developers: [
          "docs/developers/plugin-quickstart.md",
          "docs/developers/plugin-api.md",
          "docs/developers/themes.md"
        ],
        "Architecture & Specifications": [
          "docs/architecture/overview.md",
          "docs/architecture/requirements.md",
          "docs/architecture/sync-protocol.md",
          "docs/architecture/local-storage.md",
          "docs/architecture/accessibility.md",
          "docs/architecture/security/threat-model.md",
          "docs/architecture/security/authorization.md",
          "docs/architecture/crypto/algorithms.md",
          "docs/architecture/crypto/key-hierarchy.md",
          "docs/architecture/crypto/wire-format.md"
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
