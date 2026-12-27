defmodule RefmdWeb.Router do
  use RefmdWeb, :router

  defp load_current_user(conn, opts), do: RefmdWeb.Session.load_current_user(conn, opts)

  pipeline :browser do
    plug :accepts, ["html"]
    plug :fetch_session
    plug :fetch_flash
    plug :put_root_layout, html: {RefmdWeb.Layouts, :root}
    plug :protect_from_forgery
    plug :put_secure_browser_headers
    plug :load_current_user
  end

  # Server-rendered pages, such as login, which the client application does
  # not render.
  pipeline :page do
    plug :put_root_layout, html: {RefmdWeb.Layouts, :page_root}
    plug RefmdWeb.Plugs.PageSecurity
  end

  pipeline :api do
    plug :accepts, ["json"]
    plug :fetch_session
    plug :load_current_user
    plug RefmdWeb.Plugs.ApiUser
    plug RefmdWeb.Plugs.ApiCsrf, format: :json
  end

  # Binary attachment chunk uploads/downloads (`application/octet-stream`).
  pipeline :api_binary do
    plug :fetch_session
    plug :load_current_user
    plug RefmdWeb.Plugs.ApiUser
    plug RefmdWeb.Plugs.ApiCsrf, format: :binary
  end

  # Guard for trailing deep links (`/:workspace`, `/:workspace/:document`) so
  # non-ID unknown paths return 404 before `:browser` runs `accepts(["html"])`.
  pipeline :deep_link do
    plug RefmdWeb.Plugs.DeepLinkGuard
  end

  # The pages that load the web client.
  pipeline :client do
    plug RefmdWeb.Plugs.AppSecurity
  end

  scope "/", RefmdWeb do
    pipe_through [:browser, :client]

    get "/", PageController, :home
    # Share links open the web client, which reads the link secret from the
    # URL fragment that browsers never send (wire format, section 7.3).
    get "/s/:workspace/:link", PageController, :home
    get "/settings", PageController, :settings
    get "/settings/:page", PageController, :settings
  end

  scope "/", RefmdWeb do
    pipe_through [:browser, :page]

    get "/login", LoginController, :new
    post "/login/continue", LoginController, :continue
    get "/login/password", LoginController, :password_form
    post "/login/password", LoginController, :password
    post "/login/password/reset/request", LoginController, :request_password_reset
    get "/login/password/reset", LoginController, :password_reset_form
    post "/login/password/reset", LoginController, :password_reset
    get "/register", LoginController, :register_form
    post "/register", LoginController, :register
    post "/login/code/request", LoginController, :request_code
    get "/login/code", LoginController, :code_form
    post "/login/code", LoginController, :code
    post "/logout", LoginController, :sign_out
    post "/oauth/consent", ConsentController, :decide

    post "/login/passkey/options", PasskeyController, :authentication_options
    post "/login/passkey", PasskeyController, :authenticate
    post "/account/passkeys/options", PasskeyController, :registration_options
    post "/account/passkeys", PasskeyController, :register
    get "/account/link/:provider", AuthController, :link

    # External OAuth2/OIDC sign-in; password, email code, and passkeys use LoginController.
    get "/auth/user/:provider", AuthController, :request
    get "/auth/user/:provider/callback", AuthController, :callback
    post "/auth/user/:provider/callback", AuthController, :callback
  end

  # Published pages: plaintext documents without scripts (docs/sync.md,
  # section 8.4). Operators serve them from a separate origin.
  scope "/p", RefmdWeb do
    get "/site/:site_slug", PublicationController, :site
    get "/site/:site_slug/feed.xml", PublicationController, :site_feed
    get "/:slug", PublicationController, :show
    get "/:slug/og.png", PublicationController, :og_image
    get "/:slug/feed.xml", PublicationController, :feed
  end

  scope "/", RefmdWeb do
    get "/sitemap.xml", PublicationController, :sitemap
    get "/metrics", MetricsController, :index
  end

  # Guests have no account; they authenticate with the share link's access
  # token.
  pipeline :public_api do
    plug :accepts, ["json"]
  end

  # Authenticated Server-to-Server (S2S) federation endpoints signed with ML-DSA-87.
  pipeline :s2s_api do
    plug :accepts, ["json"]
    plug RefmdWeb.Plugs.S2sAuth
  end

  scope "/.well-known/refmd", RefmdWeb do
    get "/server", WellKnownController, :server
    get "/client", WellKnownController, :client
  end

  scope "/_refmd/key/v1", RefmdWeb do
    pipe_through :public_api

    get "/server", FederationKeyController, :server
  end

  scope "/_refmd/federation/v1", RefmdWeb do
    pipe_through :s2s_api

    get "/accounts/resolve", FederationController, :resolve_account
    get "/accounts/:account/records", FederationController, :account_records
    post "/invites/:workspace", FederationController, :receive_invite
    post "/workspaces/:workspace/join", FederationController, :join_workspace
    put "/transactions/:txn_id", FederationController, :receive_transaction
    post "/workspaces/:workspace/missing", FederationController, :missing_entries
    get "/workspaces/:workspace/state", FederationController, :workspace_state
    put "/presence", FederationController, :receive_presence

    get "/workspaces/:workspace/attachments/:attachment/chunks/:index",
        FederationController,
        :get_attachment_chunk
  end

  scope "/api", RefmdWeb do
    pipe_through :public_api

    post "/guests", GuestController, :register
    post "/guests/link", GuestController, :link
    get "/server", ServerController, :show

    put "/guests/workspaces/:workspace/attachments/:attachment/chunks/:index",
        AttachmentController,
        :guest_put_chunk

    get "/guests/workspaces/:workspace/attachments/:attachment/chunks/:index",
        AttachmentController,
        :guest_get_chunk
  end

  # Browser-initiated JSON session termination: works even when the session
  # has already expired, guarded by `ApiCsrf` (`Sec-Fetch-Site` / `Origin` /
  # `Referer` + non-form media type).
  pipeline :api_session do
    plug :accepts, ["json"]
    plug :fetch_session
    plug :assign_cookie_auth
    plug RefmdWeb.Plugs.ApiCsrf, format: :json
  end

  scope "/api/session", RefmdWeb do
    pipe_through :api_session

    post "/logout", SessionController, :logout
  end

  # Browser-initiated W3C DBSC registration and refresh requests (no CSRF form
  # token; guarded by `Sec-Fetch-Site` same-origin checks and device key proofs).
  pipeline :dbsc do
    plug :accepts, ["json"]
    plug :fetch_session
    plug :fetch_cookies
  end

  scope "/api/dbsc", RefmdWeb do
    pipe_through :dbsc

    post "/register", DbscController, :register
    post "/refresh", DbscController, :refresh
  end

  # Raw WebSocket upgrade for the zero-knowledge Git relay (authenticated via
  # single-use token issued by POST /api/git-relay/token).
  scope "/api", RefmdWeb do
    get "/git-relay/connect", GitRelayController, :connect
  end

  scope "/api", RefmdWeb do
    pipe_through :api

    post "/socket-token", ApiController, :socket_token
    post "/git-relay/token", GitRelayController, :token
    get "/push/vapid-key", PushController, :vapid_key
    post "/push/subscriptions", PushController, :create
    delete "/push/subscriptions", PushController, :delete
    post "/sign-out-everywhere", ApiController, :sign_out_everywhere
    get "/account/auth", AccountSecurityController, :auth_methods
    post "/account/password", AccountSecurityController, :set_password
    post "/account/password/reset/code", AccountSecurityController, :request_password_reset_code
    delete "/account/password", AccountSecurityController, :remove_password
    get "/account/passkeys", AccountSecurityController, :list_passkeys
    patch "/account/passkeys/:id", AccountSecurityController, :rename_passkey
    delete "/account/passkeys/:id", AccountSecurityController, :delete_passkey
    delete "/account/identities/:provider", AccountSecurityController, :unlink_identity
    post "/account/email/request", AccountSecurityController, :request_email_change
    post "/account/email/confirm", AccountSecurityController, :confirm_email_change
    get "/account/usage", ApiController, :account_usage
    get "/account/sessions", AccountSecurityController, :list_sessions
    delete "/account/sessions/:kind/:id", AccountSecurityController, :revoke_session
    get "/account/invitations", InvitationController, :received
    post "/account/invitations/:id/decline", InvitationController, :decline
    get "/account/deletion-preview", AccountSecurityController, :deletion_preview
    post "/account/delete/code", AccountSecurityController, :delete_account_code
    post "/account/delete", AccountSecurityController, :delete_account

    post "/publications", PublicationController, :publish
    post "/publications/withdraw", PublicationController, :withdraw
    post "/publications/status", PublicationController, :status
    get "/workspaces/:workspace/publications", PublicationController, :list

    get "/accounts", ApiController, :lookup_account
    get "/account/handle", FederatedInviteController, :show_handle
    get "/account/handle/available", FederatedInviteController, :handle_available
    post "/account/handle", FederatedInviteController, :claim_handle
    get "/federated-invites", FederatedInviteController, :index
    post "/federated-invites", FederatedInviteController, :create
    post "/federated-invites/:id/accept", FederatedInviteController, :accept
    post "/federated-invites/:id/decline", FederatedInviteController, :decline
    get "/invitations", InvitationController, :index
    post "/invitations", InvitationController, :create
    post "/invitations/resend", InvitationController, :resend
  end

  scope "/api", RefmdWeb do
    pipe_through :api_binary

    put "/workspaces/:workspace/attachments/:attachment/chunks/:index",
        AttachmentController,
        :put_chunk

    get "/workspaces/:workspace/attachments/:attachment/chunks/:index",
        AttachmentController,
        :get_chunk
  end

  if Application.compile_env(:refmd, :dev_routes) do
    import Phoenix.LiveDashboard.Router

    scope "/dev" do
      pipe_through :browser

      live_dashboard "/dashboard", metrics: RefmdWeb.Telemetry
      forward "/mailbox", Plug.Swoosh.MailboxPreview
    end
  end

  pipeline :attesto_phoenix_config do
    plug AttestoPhoenix.Plug.PutConfig, otp_app: :refmd
    plug RefmdWeb.Plugs.DpopPolicy
  end

  use AttestoPhoenix.Router

  scope "/" do
    attesto_routes(
      pipeline: :attesto_phoenix_config,
      openid_configuration: false,
      userinfo: false,
      introspection: false
    )
  end

  # Deep links to workspaces and documents (`/:workspace`, `/:workspace/:document`).
  # Matched last so all server routes take precedence, and guarded before
  # `:browser` so unknown paths (like `/.env` or unknown JSON endpoints) return
  # 404 rather than 406.
  scope "/", RefmdWeb do
    pipe_through [:deep_link, :browser, :client]

    get "/:workspace", PageController, :workspace
    get "/:workspace/:document", PageController, :document
  end

  defp assign_cookie_auth(conn, _opts), do: assign(conn, :api_auth_method, :cookie)
end
