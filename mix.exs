defmodule Refmd.MixProject do
  use Mix.Project

  def project do
    [
      app: :refmd,
      version: "0.1.0",
      elixir: "~> 1.17",
      description:
        "End-to-end encrypted, real-time collaborative Markdown workspace with post-quantum cryptography.",
      source_url: "https://github.com/refmdio/refmd",
      homepage_url: "https://refmd.io",
      package: package(),
      docs: docs(),
      elixirc_paths: elixirc_paths(Mix.env()),
      start_permanent: Mix.env() == :prod,
      aliases: aliases(),
      deps: deps(),
      compilers: [:phoenix_live_view] ++ Mix.compilers(),
      listeners: [Phoenix.CodeReloader],
      consolidate_protocols: Mix.env() != :dev,
      hex: [
        # Assent's Sign in with Apple strategy, which RefMD does not use.
        # AshAuthentication pins Assent below 0.3, where the fix is, until its
        # next major release.
        ignore_advisories: ["EEF-CVE-2026-117656"]
      ]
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
      preferred_envs: [precommit: :test]
    ]
  end

  # Specifies which paths to compile per environment.
  defp elixirc_paths(:test), do: ["lib", "test/support"]
  defp elixirc_paths(_), do: ["lib"]

  # Specifies your project dependencies.
  #
  # Type `mix help deps` for examples and options.
  defp deps do
    [
      {:rekindle, "~> 0.1.16"},
      {:sourceror, "~> 1.8", only: [:dev, :test]},
      {:igniter, "~> 0.8", only: [:dev, :test], runtime: false},
      {:ash_phoenix, "~> 2.0"},
      {:ash_authentication, "~> 4.15"},
      {:ash_authentication_phoenix, "~> 2.17"},
      {:argon2_elixir, "~> 4.1"},
      {:wax_, "~> 0.7.1"},
      {:attesto_phoenix, "~> 5.0"},
      {:ash_postgres, "~> 2.0"},
      {:oban, "~> 2.24"},
      {:hammer, "~> 7.6"},
      {:ash_oban, "~> 0.10"},
      {:ash, "~> 3.0"},
      {:phoenix, "~> 1.8.17"},
      {:phoenix_ecto, "~> 4.5"},
      {:ecto_sql, "~> 3.13"},
      {:postgrex, ">= 0.0.0"},
      {:phoenix_html, "~> 4.1"},
      {:phoenix_live_reload, "~> 1.2", only: :dev},
      {:phoenix_live_view, "~> 1.2.0"},
      {:lazy_html, ">= 0.1.0", only: :test},
      {:phoenix_live_dashboard, "~> 0.9"},
      {:daisyui,
       github: "saadeghi/daisyui",
       tag: "v5.5.20",
       sparse: "packages/bundle",
       only: :dev,
       app: false,
       compile: false,
       depth: 1},
      {:swoosh, "~> 1.16"},
      {:gen_smtp, "~> 1.3"},
      {:req, "~> 0.5"},
      {:telemetry_metrics, "~> 1.0"},
      {:telemetry_poller, "~> 1.0"},
      {:gettext, "~> 1.0"},
      {:jason, "~> 1.2"},
      {:dns_cluster, "~> 0.3"},
      {:bandit, "~> 1.5"},
      {:rustler, "~> 0.38.0", runtime: false},
      {:mix_audit, "~> 2.1", only: [:dev, :test], runtime: false},
      {:ex_doc, "~> 0.37", only: :dev, runtime: false}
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
      files: ~w(lib priv/gettext priv/repo mix.exs README.md LICENSE-APACHE LICENSE-MIT docs)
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
        "docs/cli.md": [title: "Command-Line Client"],
        "docs/mcp.md": [title: "Model Context Protocol Server"],
        "docs/plugins.md": [title: "Plugins"],
        "docs/themes.md": [title: "Themes"],
        "docs/plugins/git.md": [title: "Git Synchronization Plugin"],
        "docs/plugins/journal.md": [title: "Journal Plugin"],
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
          "docs/storage.md"
        ],
        "Clients & Automation": [
          "docs/cli.md",
          "docs/mcp.md"
        ],
        Extensibility: [
          "docs/plugins.md",
          "docs/themes.md",
          "docs/plugins/git.md",
          "docs/plugins/journal.md"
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
      setup: ["deps.get", "ash.setup", "assets.setup", "assets.build", "run priv/repo/seeds.exs"],
      "ecto.setup": ["ecto.create", "ecto.migrate", "run priv/repo/seeds.exs"],
      "ecto.reset": ["ecto.drop", "ecto.setup"],
      test: ["ash.setup --quiet", "test"],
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
