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
      start_permanent: Mix.env() == :prod,
      aliases: aliases(),
      deps: deps(),
      compilers: [:phoenix_live_view] ++ Mix.compilers(),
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
      preferred_envs: [precommit: :test]
    ]
  end

  # Specifies which paths to compile per environment.
  defp elixirc_paths(:dev), do: ["lib", "test/perf"]
  defp elixirc_paths(:test), do: ["lib", "test/support", "test/perf"]
  defp elixirc_paths(_), do: ["lib"]

  # Specifies your project dependencies.
  #
  # Type `mix help deps` for examples and options.
  defp deps do
    [
      {:rekindle, "~> 0.1.16"},
      {:assent, "~> 0.3"},
      {:argon2_elixir, "~> 5.0"},
      {:wax_, "~> 0.7.1"},
      {:attesto_phoenix, "~> 5.0"},
      {:oban, "~> 2.24"},
      {:hammer, "~> 7.6"},
      {:phoenix, "~> 1.8.17"},
      {:phoenix_ecto, "~> 4.5"},
      {:ecto_sql, "~> 3.13"},
      {:postgrex, ">= 0.0.0"},
      {:phoenix_html, "~> 4.1"},
      {:phoenix_live_reload, "~> 1.2", only: :dev},
      {:phoenix_live_view, "~> 1.2.0"},
      {:phoenix_live_dashboard, "~> 0.9"},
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
      {:playwright, "~> 1.66", hex: :playwright_ex, only: [:dev, :test], runtime: false},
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
      files:
        ~w(lib Cargo.toml Cargo.lock crates/protocol crates/markdown crates/perf-support native/refmd_nif native/refmd_renderer priv/gettext priv/repo mix.exs README.md LICENSE-APACHE LICENSE-MIT docs)
    ]
  end

  defp docs do
    [
      name: "RefMD",
      main: "readme",
      logo: "priv/static/images/icon-192.png",
      source_url: "https://github.com/refmdio/refmd",
      homepage_url: "https://refmd.io",
      filter_modules: fn mod, _meta ->
        name = Atom.to_string(mod)

        not (String.starts_with?(name, "Elixir.PerfHarness.") or
               String.starts_with?(name, "Elixir.Refmd.Perf.") or
               name == "Elixir.Mix.Tasks.Refmd.Perf")
      end,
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
        "refmd.optimize_web --env",
        "rekindle.build web --release",
        "refmd.optimize_web --wasm-opt",
        "phx.digest",
        "refmd.optimize_web --compress"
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
