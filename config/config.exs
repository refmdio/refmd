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
  client_store: Refmd.OAuth.ClientStore,
  principal_store: Refmd.OAuth.PrincipalStore,
  principal_kinds: {Refmd.OAuth.PrincipalStore, :principal_kinds},
  scope_policy: Refmd.OAuth.ScopePolicy,
  consent_policy: RefmdWeb.OAuth.ConsentPolicy,
  event_sink: Refmd.OAuth.EventSink,
  oauth_path_prefix: "/oauth",
  openid_provider: false,
  scopes_supported: ["refmd", "offline_access"],
  protected_resource_scopes_supported: ["refmd"],
  code_store: AttestoPhoenix.Store.EctoCodeStore,
  refresh_store: AttestoPhoenix.Store.EctoRefreshStore,
  nonce_store: AttestoPhoenix.Store.EctoNonceStore,
  replay_check: {AttestoPhoenix.Store.EctoReplayCheck, :check_and_record},
  par_store: AttestoPhoenix.Store.EctoPARStore,
  par_ttl: 600,
  require_pushed_authorization_requests: true,
  consent_grant_store: AttestoPhoenix.Store.EctoConsentGrantStore,
  sweep_interval_ms: 60_000,
  access_token_ttl: 900,
  post_quantum_signatures: true,
  dpop_enabled: true,
  dpop_bound_access_tokens_required: true,
  dpop_nonce_required: true,
  require_https: true,
  registration_enabled: false

# `mix phx.digest` also compresses the web client's WebAssembly, which makes
# up most of its download.
config :phoenix,
  gzippable_exts: ~w(.js .map .css .txt .text .html .json .svg .eot .ttf .wasm)

# The web client runs its engine in a dedicated worker (docs/storage.md,
# section 3), and each plugin in a worker of its own (docs/plugins.md,
# section 6).
config :refmd, Rekindle,
  plugin: Rekindle.Plugin.GPUI,
  targets: [
    web: [
      profiles: [dev: "dev", release: "web-release"],
      wasm_opt: [
        args: [
          "-O1",
          "--merge-similar-functions",
          "--enable-bulk-memory",
          "--enable-nontrapping-float-to-int",
          "--enable-sign-ext",
          "--enable-mutable-globals",
          "--enable-simd",
          "--enable-reference-types",
          "--enable-multivalue",
          "--strip-debug",
          "--strip-producers"
        ]
      ],
      workers: [
        store: [
          package: "refmd-engine",
          binary: "web-worker",
          features: ["web-worker"],
          wasm_opt: [
            args: [
              "-O1",
              "--enable-bulk-memory",
              "--enable-nontrapping-float-to-int",
              "--enable-sign-ext",
              "--enable-mutable-globals",
              "--enable-simd",
              "--enable-reference-types",
              "--enable-multivalue",
              "--strip-debug",
              "--strip-producers"
            ]
          ]
        ],
        plugin: [package: "refmd-plugins", binary: "plugin-worker", features: ["plugin-worker"]],
        nvim: [package: "refmd-nvim-worker", binary: "nvim-worker", features: ["nvim-worker"]],
        git: [
          package: "refmd-git-transport",
          binary: "git-transport-worker",
          features: ["web-worker"]
        ]
      ]
    ],
    desktop: []
  ]

# Login methods and the registration policy (docs/sync.md, section 11).
# OpenID Connect also needs `config :refmd, :oidc, ...`.
config :refmd, Refmd.Accounts,
  login_methods: [:password, :email_code, :passkey],
  registration: :open

config :refmd,
  ecto_repos: [Refmd.Repo],
  generators: [timestamp_type: :utc_datetime],
  public_url: "http://localhost:4000"

# Configure the endpoint
config :refmd, RefmdWeb.Endpoint,
  url: [host: "localhost"],
  adapter: Bandit.PhoenixAdapter,
  # ML-DSA-87 DPoP proof headers (~10 KiB) exceed Bandit's 10,000-byte HTTP/1.1 default,
  # and E2EE sync submissions (up to 8 MiB binary, larger when base64-encoded in JSON
  # Phoenix V2 frames and fragmented by browsers) exceed Bandit's 8,000,000-byte WebSocket
  # defaults (`max_frame_size` and `max_fragmented_message_size`).
  http: [
    http_1_options: [max_header_length: 32_768],
    websocket_options: [
      max_frame_size: 16 * 1024 * 1024,
      max_fragmented_message_size: 16 * 1024 * 1024
    ]
  ],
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

# Background jobs: retention runs daily (docs/sync.md, section 8.3),
# federation outbox delivery runs concurrently on its own queue.
config :refmd, Oban,
  repo: Refmd.Repo,
  queues: [maintenance: 1, federation: 4],
  plugins: [{Oban.Plugins.Cron, crontab: [{"17 3 * * *", Refmd.Sync.Retention}]}]

# Attachment chunks are kept on the local file system by default; production
# deployments configure S3-compatible storage in runtime.exs.
config :refmd, Refmd.Storage,
  adapter: Refmd.Storage.Local,
  root: Path.expand("../priv/storage/#{config_env()}", __DIR__)

# Configure Elixir's Logger
config :logger, :default_formatter,
  format: "$time $metadata[$level] $message\n",
  metadata: [:request_id]

# Use Jason for JSON parsing in Phoenix
config :phoenix, :json_library, Jason

# Import environment specific config. This must remain at the bottom
# of this file so it overrides the configuration defined above.
import_config "#{config_env()}.exs"
