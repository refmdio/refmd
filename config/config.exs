# This file is responsible for configuring your application
# and its dependencies with the aid of the Config module.
#
# This configuration file is loaded before any dependency and
# is restricted to this project.

# General application configuration
import Config

# The OAuth 2.0 authorization server for native and command-line clients
# (docs/sync.md, section 2). The issuer, audience, and signing key are set per
# environment.
config :attesto_phoenix, otp_app: :refmd, repo: Refmd.Repo

config :refmd, AttestoPhoenix.Config,
  issuer: "https://localhost:4000",
  audience: "https://localhost:4000/api",
  keystore: Attesto.Keystore.Static,
  repo: Refmd.Repo,
  schema_prefix: nil,
  client_store: Refmd.AuthZ.ClientStore,
  principal_store: Refmd.AuthZ.PrincipalStore,
  principal_kinds: {Refmd.AuthZ.PrincipalStore, :principal_kinds},
  scope_policy: Refmd.AuthZ.ScopePolicy,
  consent_policy: Refmd.AuthZ.ConsentPolicy,
  event_sink: Refmd.AuthZ.EventSink,
  oauth_path_prefix: "/oauth",
  openid_provider: false,
  scopes_supported: ["refmd", "offline_access"],
  protected_resource_scopes_supported: ["refmd"],
  code_store: AttestoPhoenix.Store.EctoCodeStore,
  refresh_store: AttestoPhoenix.Store.EctoRefreshStore,
  nonce_store: AttestoPhoenix.Store.EctoNonceStore,
  replay_check: {AttestoPhoenix.Store.EctoReplayCheck, :check_and_record},
  par_store: AttestoPhoenix.Store.EctoPARStore,
  consent_grant_store: AttestoPhoenix.Store.EctoConsentGrantStore,
  sweep_interval_ms: 60_000,
  access_token_ttl: 900,
  dpop_enabled: true,
  dpop_nonce_required: false,
  require_https: true,
  registration_enabled: false

# `mix phx.digest` also compresses the web client's WebAssembly, which makes
# up most of its download.
config :phoenix,
  gzippable_exts: ~w(.js .map .css .txt .text .html .json .svg .eot .ttf .wasm)

# The web client runs its engine in a dedicated worker (docs/storage.md,
# section 3).
config :refmd, Rekindle,
  plugin: Rekindle.Plugin.GPUI,
  targets: [
    web: [
      profiles: [dev: "dev", release: "web-release"],
      workers: [
        store: [package: "refmd-engine", binary: "web-worker", features: ["web-worker"]]
      ]
    ],
    desktop: []
  ]

# These enable behaviors that will become the default in the next major
# version of Ash. Setting them now opts your application into the new
# behavior and ensures a seamless upgrade. See the backwards compatibility
# guide for an explanation of each setting:
# https://hexdocs.pm/ash/backwards-compatibility-config.html
config :ash,
  allow_forbidden_field_for_relationships_by_default: true,
  include_embedded_source_by_default?: false,
  show_keysets_for_all_actions?: false,
  default_page_type: :keyset,
  policies: [no_filter_static_forbidden_reads?: false],
  keep_read_action_loads_when_loading?: false,
  default_actions_require_atomic?: true,
  read_action_after_action_hooks_in_order?: true,
  bulk_actions_default_to_errors?: true,
  transaction_rollback_on_error?: true,
  redact_sensitive_values_in_errors?: true,
  default_string_length_count: :codepoints,
  infer_generic_action_reactors?: false,
  many_to_many_destroy_destination_on_match?: true,
  known_types: [AshPostgres.Timestamptz, AshPostgres.TimestamptzUsec]

config :spark,
  formatter: [
    remove_parens?: true,
    "Ash.Resource": [
      section_order: [
        :postgres,
        :resource,
        :code_interface,
        :actions,
        :policies,
        :pub_sub,
        :preparations,
        :changes,
        :validations,
        :multitenancy,
        :attributes,
        :relationships,
        :calculations,
        :aggregates,
        :identities
      ]
    ],
    "Ash.Domain": [section_order: [:resources, :policies, :authorization, :domain, :execution]]
  ]

# Login methods and the registration policy (docs/sync.md, section 11).
# OpenID Connect also needs `config :refmd, :oidc, ...`.
config :refmd, Refmd.Accounts,
  login_methods: [:password, :email_code, :passkey],
  registration: :open

config :refmd,
  ecto_repos: [Refmd.Repo],
  ash_domains: [Refmd.Sync, Refmd.Accounts],
  generators: [timestamp_type: :utc_datetime]

# Configure the endpoint
config :refmd, RefmdWeb.Endpoint,
  url: [host: "localhost"],
  adapter: Bandit.PhoenixAdapter,
  render_errors: [
    formats: [html: RefmdWeb.ErrorHTML, json: RefmdWeb.ErrorJSON],
    layout: false
  ],
  pubsub_server: Refmd.PubSub,
  live_view: [signing_salt: "vTzeWd5T"]

# Configure LiveView
config :phoenix_live_view,
  # the attribute set on all root tags. Used for Phoenix.LiveView.ColocatedCSS.
  root_tag_attribute: "phx-r"

# Configure the mailer
#
# By default it uses the "Local" adapter which stores the emails
# locally. You can see the emails in your browser, at "/dev/mailbox".
#
# For production it's recommended to configure a different adapter
# at the `config/runtime.exs`.
config :refmd, Refmd.Mailer, adapter: Swoosh.Adapters.Local

# Background jobs: retention runs daily (docs/sync.md, section 8.3).
config :refmd, Oban,
  repo: Refmd.Repo,
  queues: [maintenance: 1],
  plugins: [{Oban.Plugins.Cron, crontab: [{"17 3 * * *", Refmd.Sync.Retention}]}]

# Attachment chunks are kept on the local file system by default; production
# deployments configure S3-compatible storage in runtime.exs.
config :refmd, Refmd.Storage,
  adapter: Refmd.Storage.Local,
  root: Path.expand("../priv/storage/#{config_env()}", __DIR__)

# Configure esbuild (the version is required)
config :esbuild,
  version: "0.25.4",
  refmd: [
    args:
      ~w(js/app.js --bundle --target=es2022 --outdir=../priv/static/assets/js --external:/fonts/* --external:/images/* --alias:@=.),
    cd: Path.expand("../assets", __DIR__),
    env: %{"NODE_PATH" => [Path.expand("../deps", __DIR__), Mix.Project.build_path()]}
  ]

# Configure tailwind (the version is required)
config :tailwind,
  version: "4.3.3",
  refmd: [
    args: ~w(
      --input=assets/css/app.css
      --output=priv/static/assets/css/app.css
    ),
    cd: Path.expand("..", __DIR__),
    env: %{"NODE_PATH" => [Path.expand("../deps", __DIR__), Mix.Project.build_path()]}
  ]

# Configure Elixir's Logger
config :logger, :default_formatter,
  format: "$time $metadata[$level] $message\n",
  metadata: [:request_id]

# Use Jason for JSON parsing in Phoenix
config :phoenix, :json_library, Jason

# Import environment specific config. This must remain at the bottom
# of this file so it overrides the configuration defined above.
import_config "#{config_env()}.exs"
