import Config

# Configure your database
#
# The MIX_TEST_PARTITION environment variable can be used
# to provide built-in test partitioning in CI environment.
# Run `mix help test` for more information.
# The pool is capped so that tests share PostgreSQL with development
# servers without exceeding its connection limit.
config :refmd, Refmd.Repo,
  username: "postgres",
  password: "postgres",
  hostname: "localhost",
  database: "refmd_test#{System.get_env("MIX_TEST_PARTITION")}",
  pool: Ecto.Adapters.SQL.Sandbox,
  pool_size: min(System.schedulers_online() * 2, 20)

# We don't run a server during test. If one is required,
# you can enable the server option below.
config :refmd, RefmdWeb.Endpoint,
  http: [ip: {127, 0, 0, 1}, port: 4002],
  secret_key_base: "mh354ULjRCY7xvzdkLIerQG5hQKbqnZrQFyFIvO1rdl1V8n3t0rRD2OrUAPxxIO4",
  server: false

# In test we don't send emails
config :refmd, Refmd.Mailer, adapter: Swoosh.Adapters.Test

config :refmd, :public_url, "http://localhost:4002"

config :refmd, :token_signing_secret, "test-only-token-signing-secret-0123456789abcdef"

# Disable swoosh api client as it is only required for production adapters
config :swoosh, :api_client, false

# Print only warnings and errors during test
config :logger, level: :warning

# Initialize plugs at runtime for faster test compilation
config :phoenix, :plug_init_mode, :runtime

# Enable helpful, but potentially expensive runtime checks
config :phoenix_live_view,
  enable_expensive_runtime_checks: true

# Sort query params output of verified routes for robust url comparisons
config :phoenix,
  sort_verified_routes_query_params: true

# Tests and local development serve the authorization server over HTTP.
config :refmd, AttestoPhoenix.Config, require_https: false
config :refmd, :start_sweeper, false

config :refmd, Refmd.Storage,
  adapter: Refmd.Storage.Local,
  root: Path.join(System.tmp_dir!(), "refmd-test-storage")

config :refmd, Oban, testing: :manual

# Tests may fix the server's clock (Refmd.Clock).
config :refmd, :clock_overridable, true

# Federation defaults in tests (loopback enabled for local multi-server tests).
config :refmd, Refmd.Federation,
  enabled: true,
  server_name: "alpha.test",
  allowlist: [],
  denylist: [],
  allowed_cidrs: [],
  key_encryption_secret: "mh354ULjRCY7xvzdkLIerQG5hQKbqnZrQFyFIvO1rdl1V8n3t0rRD2OrUAPxxIO4",
  allow_loopback: true
