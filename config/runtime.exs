import Config

# Development and test sign access tokens with a P-384 key generated at boot,
# because ML-DSA needs an OpenSSL release that not every development system
# has. Production signs them with ML-DSA-87 (below).
if config_env() in [:dev, :test] do
  config :attesto_phoenix,
    refresh_successor_secret: "development-only-refresh-successor-secret-0123456789"

  config :attesto, Attesto.Keystore.Static,
    signing_pem: X509.PrivateKey.new_ec(:secp384r1) |> X509.PrivateKey.to_pem()
end

# config/runtime.exs is executed for all environments, including
# during releases. It is executed after compilation and before the
# system starts, so it is typically used to load production configuration
# and secrets from environment variables or elsewhere. Do not define
# any compile-time configuration in here, as it won't be applied.
# The block below contains prod specific runtime configuration.

# ## Using releases
#
# If you use `mix release`, you need to explicitly enable the server
# by passing the PHX_SERVER=true when you start it:
#
#     PHX_SERVER=true bin/refmd start
#
# Alternatively, you can use `mix phx.gen.release` to generate a `bin/server`
# script that automatically sets the env var above.
if System.get_env("PHX_SERVER") in ["true", "1"] do
  config :refmd, RefmdWeb.Endpoint, server: true
end

config :refmd,
       :web_client_enabled,
       System.get_env("REFMD_WEB_CLIENT") not in ~w(false 0 off)

git_relay_ports =
  case System.get_env("REFMD_GIT_RELAY_ALLOWED_PORTS") do
    nil ->
      [443, 22]

    value ->
      value
      |> String.split(",", trim: true)
      |> Enum.map(&(&1 |> String.trim() |> String.to_integer()))
  end

git_relay_hosts =
  case System.get_env("REFMD_GIT_RELAY_ALLOWED_HOSTS") do
    nil ->
      :any

    "" ->
      :any

    value ->
      value
      |> String.split(",", trim: true)
      |> Enum.map(&(&1 |> String.trim() |> String.downcase()))
  end

config :refmd, :git_relay,
  enabled: System.get_env("REFMD_GIT_RELAY_ENABLED") not in ~w(false 0 off),
  url: System.get_env("REFMD_GIT_RELAY_URL"),
  allowed_ports: git_relay_ports,
  allowed_hosts: git_relay_hosts

if metrics_token = System.get_env("REFMD_METRICS_TOKEN") do
  if String.trim(metrics_token) != "" do
    config :refmd, :metrics_token, String.trim(metrics_token)
  end
end

if System.get_env("REFMD_RATE_LIMIT_BACKEND") == "postgres" do
  config :refmd, Refmd.RateLimit, backend: :postgres
end

parse_server_list = fn env_name ->
  case System.get_env(env_name) do
    nil ->
      []

    "" ->
      []

    value ->
      value
      |> String.split(",", trim: true)
      |> Enum.map(&(&1 |> String.trim() |> String.downcase()))
      |> Enum.reject(&(&1 == ""))
      |> Enum.uniq()
  end
end

federation_server_name =
  case System.get_env("REFMD_SERVER_NAME") do
    raw when is_binary(raw) and raw != "" ->
      raw |> String.trim() |> String.downcase()

    _ ->
      (System.get_env("PHX_HOST") || "localhost") |> String.trim() |> String.downcase()
  end

if config_env() != :test do
  federation_enabled =
    case System.get_env("REFMD_FEDERATION_ENABLED") do
      nil -> true
      "" -> true
      val -> String.downcase(String.trim(val)) not in ~w(false 0 off)
    end

  federation_allowed_cidrs = parse_server_list.("REFMD_FEDERATION_ALLOWED_CIDRS")

  if federation_allowed_cidrs != [] and Code.ensure_loaded?(Attesto.IPAddress) do
    _ = Attesto.IPAddress.parse_cidrs!(federation_allowed_cidrs)
  end

  federation_key_secret =
    case System.get_env("REFMD_SERVER_KEY_ENCRYPTION_SECRET") do
      s when is_binary(s) and s != "" -> s
      _ -> Application.get_env(:refmd, Refmd.Federation, [])[:key_encryption_secret]
    end

  config :refmd, Refmd.Federation,
    enabled: federation_enabled,
    server_name: federation_server_name,
    delegate_server: System.get_env("REFMD_FEDERATION_DELEGATE_SERVER"),
    allowlist: parse_server_list.("REFMD_FEDERATION_ALLOWLIST"),
    denylist: parse_server_list.("REFMD_FEDERATION_DENYLIST"),
    allowed_cidrs: federation_allowed_cidrs,
    key_encryption_secret: federation_key_secret,
    allow_loopback:
      config_env() != :prod and System.get_env("REFMD_FEDERATION_ALLOW_LOOPBACK") in ~w(true 1 on)
end

port = String.to_integer(System.get_env("PORT", "4000"))
config :refmd, RefmdWeb.Endpoint, http: [port: port]

if config_env() == :dev do
  config :refmd, :public_url, "http://localhost:#{port}"
end

if config_env() == :dev do
  # Reload browser tabs when matching files change.
  config :refmd, RefmdWeb.Endpoint,
    live_reload: [
      web_console_logger: true,
      patterns: [
        # Static assets, except user uploads
        ~r"priv/static/(?!uploads/).*\.(js|css|png|jpeg|jpg|gif|svg)$"E,
        # Gettext translations
        ~r"priv/gettext/.*\.po$"E,
        # Router, Controllers, LiveViews and LiveComponents
        ~r"lib/refmd_web/router\.ex$"E,
        ~r"lib/refmd_web/(controllers|live|components)/.*\.(ex|heex)$"E
      ]
    ]
end

# A release's one-off commands (`bin/refmd eval`) read the deployment's
# configuration only when DATABASE_URL is set, so that the key generator runs
# without any configuration.
if config_env() == :prod and
     (System.get_env("RELEASE_COMMAND") != "eval" or System.get_env("DATABASE_URL") != nil) do
  database_url =
    System.get_env("DATABASE_URL") ||
      raise """
      environment variable DATABASE_URL is missing.
      For example: ecto://USER:PASS@HOST/DATABASE
      """

  maybe_ipv6 = if System.get_env("ECTO_IPV6") in ~w(true 1), do: [:inet6], else: []

  config :refmd, Refmd.Repo,
    # ssl: true,
    url: database_url,
    pool_size: String.to_integer(System.get_env("POOL_SIZE") || "10"),
    # For machines with several cores, consider starting multiple pools of `pool_size`
    # pool_count: 4,
    socket_options: maybe_ipv6

  # The secret key base is used to sign/encrypt cookies and other secrets.
  # A default value is used in config/dev.exs and config/test.exs but you
  # want to use a different value for prod and you most likely don't want
  # to check this value into version control, so we use an environment
  # variable instead.
  config :refmd,
         :token_signing_secret,
         System.get_env("TOKEN_SIGNING_SECRET") ||
           raise("""
           environment variable TOKEN_SIGNING_SECRET is missing.
           You can generate one by calling: mix phx.gen.secret
           """)

  allowed_login_methods = %{
    "password" => :password,
    "email_code" => :email_code,
    "passkey" => :passkey,
    "oidc" => :oidc,
    "github" => :github
  }

  login_methods =
    case System.get_env("REFMD_LOGIN_METHODS") do
      nil ->
        [:password, :email_code, :passkey]

      value ->
        value
        |> String.split(",", trim: true)
        |> Enum.map(&String.trim/1)
        |> Enum.map(fn method ->
          Map.get(allowed_login_methods, method) ||
            raise "unknown REFMD_LOGIN_METHODS value: #{inspect(method)}"
        end)
    end

  config :refmd, Refmd.Accounts,
    login_methods: login_methods,
    registration:
      if(System.get_env("REFMD_REGISTRATION") == "invite_only", do: :invite_only, else: :open)

  if issuer = System.get_env("REFMD_OIDC_BASE_URL") do
    config :refmd, :oidc,
      base_url: issuer,
      client_id: System.fetch_env!("REFMD_OIDC_CLIENT_ID"),
      client_secret: System.fetch_env!("REFMD_OIDC_CLIENT_SECRET"),
      redirect_uri: System.fetch_env!("REFMD_OIDC_REDIRECT_URI"),
      name: System.get_env("REFMD_OIDC_NAME")
  end

  if raw_oidc_providers = System.get_env("REFMD_OIDC_PROVIDERS") do
    if String.trim(raw_oidc_providers) != "" do
      case JSON.decode(raw_oidc_providers) do
        {:ok, %{} = providers} ->
          config :refmd, :oidc_providers, providers

        _ ->
          raise "REFMD_OIDC_PROVIDERS must be a JSON object mapping provider slug to config"
      end
    end
  end

  if github_client_id = System.get_env("REFMD_GITHUB_CLIENT_ID") do
    config :refmd, :github,
      client_id: github_client_id,
      client_secret: System.fetch_env!("REFMD_GITHUB_CLIENT_SECRET"),
      redirect_uri: System.fetch_env!("REFMD_GITHUB_REDIRECT_URI")
  end

  # Trusted reverse-proxy CIDRs governing `x-forwarded-proto` and
  # `x-forwarded-for` across `TrustedProxy`, `RateLimit`, and `AttestoPhoenix`.
  #
  # - When `REFMD_TRUSTED_PROXIES` is set, only those CIDRs / IPs (or the
  #   `loopback` / `private` presets) are trusted.
  # - When `REFMD_TRUSTED_PROXIES` is unset and legacy `REFMD_BEHIND_PROXY=true`
  #   is set, loopback and RFC 1918 / RFC 6598 / RFC 4193 private networks are
  #   trusted (never arbitrary public IPs).
  # - When neither is set, no proxy headers are trusted (fail-closed).
  behind_proxy? = System.get_env("REFMD_BEHIND_PROXY") in ~w(true 1)

  trusted_proxies =
    case System.get_env("REFMD_TRUSTED_PROXIES") do
      raw when is_binary(raw) and raw != "" ->
        RefmdWeb.Plugs.TrustedProxy.parse_env(raw)

      _ ->
        if behind_proxy?, do: RefmdWeb.Plugs.TrustedProxy.private_cidrs(), else: []
    end

  config :refmd, :trusted_proxies, trusted_proxies

  # The OAuth authorization server signs access tokens with an ML-DSA-87 key,
  # given as an RFC 9964 private AKP JWK (see `mix refmd.gen.oauth_key`).
  host = System.get_env("PHX_HOST") || "example.com"

  publication_url = System.get_env("REFMD_PUBLICATION_URL")

  publication_host =
    with url when is_binary(url) and url != "" <- publication_url,
         %URI{host: pub_host} when is_binary(pub_host) and pub_host != "" <- URI.parse(url) do
      [pub_host]
    else
      _ -> []
    end

  extra_hosts =
    case System.get_env("REFMD_ALLOWED_HOSTS") do
      raw when is_binary(raw) and raw != "" ->
        raw
        |> String.split(",", trim: true)
        |> Enum.map(&String.trim/1)
        |> Enum.reject(&(&1 == ""))

      _ ->
        []
    end

  local_aliases =
    if String.downcase(host) in ["localhost", "127.0.0.1", "::1", "[::1]"],
      do: ["localhost", "127.0.0.1", "::1", "[::1]"],
      else: []

  federation_host =
    federation_server_name
    |> String.split(":", parts: 2)
    |> List.first()
    |> case do
      nil -> []
      "" -> []
      h -> [h]
    end

  allowed_hosts =
    ([host] ++ local_aliases ++ publication_host ++ federation_host ++ extra_hosts)
    |> Enum.map(&String.downcase/1)
    |> Enum.uniq()

  config :refmd, :allowed_hosts, allowed_hosts

  if System.get_env("REFMD_PUBLIC_READYZ") in ~w(true 1) do
    config :refmd, :public_readyz, true
  end

  config :refmd, AttestoPhoenix.Config,
    issuer: "https://#{host}",
    audience: "https://#{host}/api",
    keystore: Attesto.Keystore.Static,
    access_token_keystore: Attesto.Keystore.StaticAKP,
    post_quantum_signatures: true,
    trusted_proxies: trusted_proxies

  # AttestoPhoenix requires a classical general :keystore even when
  # openid_provider is false and access tokens use ML-DSA-87 on
  # :access_token_keystore. RefMD issues only access tokens, so this key is
  # never used to sign tokens.
  config :attesto, Attesto.Keystore.Static,
    signing_pem: X509.PrivateKey.new_ec(:secp384r1) |> X509.PrivateKey.to_pem()

  config :attesto, Attesto.Keystore.StaticAKP,
    signing_jwk: JSON.decode!(System.fetch_env!("REFMD_OAUTH_SIGNING_JWK"))

  config :attesto_phoenix,
    refresh_successor_secret: System.fetch_env!("REFMD_OAUTH_REFRESH_SECRET")

  secret_key_base =
    System.get_env("SECRET_KEY_BASE") ||
      raise """
      environment variable SECRET_KEY_BASE is missing.
      You can generate one by calling: mix phx.gen.secret
      """

  config :refmd, :dns_cluster_query, System.get_env("DNS_CLUSTER_QUERY")

  if System.get_env("REFMD_CLUSTER_STRATEGY") == "postgres" do
    config :refmd, :cluster_strategy, :postgres
  end

  config :refmd, :public_url, "https://#{host}"

  config :refmd, Refmd.Federation,
    key_encryption_secret: System.get_env("REFMD_SERVER_KEY_ENCRYPTION_SECRET") || secret_key_base

  config :refmd, RefmdWeb.Endpoint,
    url: [host: host, port: 443, scheme: "https"],
    http: [
      # Enable IPv6 and bind on all interfaces.
      # Set it to  {0, 0, 0, 0, 0, 0, 0, 1} for local network only access.
      # See the documentation on https://bandit.hexdocs.pm/Bandit.html#t:options/0
      # for details about using IPv6 vs IPv4 and loopback vs public addresses.
      ip: {0, 0, 0, 0, 0, 0, 0, 0}
    ],
    secret_key_base: secret_key_base

  # Attachment chunks: S3-compatible storage when a bucket is configured,
  # otherwise the local file system under REFMD_STORAGE_DIR.
  if bucket = System.get_env("REFMD_S3_BUCKET") do
    config :refmd, Refmd.Storage,
      adapter: Refmd.Storage.S3,
      endpoint: System.fetch_env!("REFMD_S3_ENDPOINT"),
      bucket: bucket,
      region: System.get_env("REFMD_S3_REGION", "us-east-1"),
      prefix: System.get_env("REFMD_S3_PREFIX"),
      access_key_id: System.fetch_env!("REFMD_S3_ACCESS_KEY_ID"),
      secret_access_key: System.fetch_env!("REFMD_S3_SECRET_ACCESS_KEY")
  else
    config :refmd, Refmd.Storage,
      adapter: Refmd.Storage.Local,
      root: System.get_env("REFMD_STORAGE_DIR", "/var/lib/refmd/storage")
  end

  # Retention bounds and defaults in days, as MIN:MAX:DEFAULT.
  bounds = fn name ->
    with value when is_binary(value) <- System.get_env(name),
         [min, max, default] <- value |> String.split(":") |> Enum.map(&String.to_integer/1) do
      %{min: min, max: max, default: default}
    else
      _ -> nil
    end
  end

  config :refmd,
         Refmd.Sync.Retention,
         [
           trash_days: bounds.("REFMD_TRASH_RETENTION_DAYS"),
           history_days: bounds.("REFMD_HISTORY_RETENTION_DAYS")
         ]
         |> Enum.reject(fn {_key, value} -> is_nil(value) end)

  # Storage quotas in mebibytes; unset means unlimited.
  megabytes = fn name ->
    case System.get_env(name) do
      nil -> nil
      value -> String.to_integer(value) * 1024 * 1024
    end
  end

  config :refmd, Refmd.Sync.Quotas,
    workspace_bytes: megabytes.("REFMD_WORKSPACE_QUOTA_MB"),
    account_bytes: megabytes.("REFMD_ACCOUNT_QUOTA_MB")

  # Maximum single attachment size in mebibytes (default: 100 MiB).
  if max_attachment_bytes = megabytes.("REFMD_MAX_ATTACHMENT_MB") do
    config :refmd, Refmd.Sync.Attachments, max_bytes: max_attachment_bytes
  end

  # Published pages are served from this origin when it is set, for example
  # https://pages.example.com, pointing at the same server.
  if publication_url = System.get_env("REFMD_PUBLICATION_URL") do
    config :refmd, :publication_url, publication_url
  end

  # Optional VAPID keys for Web Push wakeup alerts (RFC 8030 / RFC 8292).
  if vapid_public = System.get_env("REFMD_VAPID_PUBLIC_KEY") || System.get_env("VAPID_PUBLIC_KEY") do
    config :refmd, :vapid_public_key, vapid_public
  end

  if vapid_private =
       System.get_env("REFMD_VAPID_PRIVATE_KEY") || System.get_env("VAPID_PRIVATE_KEY") do
    config :refmd, :vapid_private_key, vapid_private
  end

  if vapid_subject = System.get_env("REFMD_VAPID_SUBJECT") || System.get_env("VAPID_SUBJECT") do
    config :refmd, :vapid_subject, vapid_subject
  end

  # The sender of login codes and invitations.
  if sender = System.get_env("REFMD_MAIL_FROM") do
    config :refmd, :mail_sender, {"RefMD", sender}
  end

  # Mail: SMTP when a relay is configured.
  # OTP 26+ verifies peer certificates by default, while gen_smtp connects by
  # resolved IP before STARTTLS; pass explicit SNI, system CA certs, and HTTPS
  # hostname matching so STARTTLS succeeds against strict relays (e.g. Google).
  if relay = System.get_env("REFMD_SMTP_RELAY") do
    config :refmd, Refmd.Mailer,
      adapter: Swoosh.Adapters.SMTP,
      relay: relay,
      port: String.to_integer(System.get_env("REFMD_SMTP_PORT", "587")),
      username: System.get_env("REFMD_SMTP_USERNAME"),
      password: System.get_env("REFMD_SMTP_PASSWORD"),
      tls: :always,
      auth: :if_available,
      tls_options: [
        verify: :verify_peer,
        cacerts: :public_key.cacerts_get(),
        depth: 3,
        server_name_indication: String.to_charlist(relay),
        customize_hostname_check: [
          match_fun: :public_key.pkix_verify_hostname_match_fun(:https)
        ]
      ]
  end
end
