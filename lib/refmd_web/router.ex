defmodule RefmdWeb.Router do
  use RefmdWeb, :router
  use AshAuthentication.Phoenix.Router

  pipeline :browser do
    plug :accepts, ["html"]
    plug :fetch_session
    plug :fetch_live_flash
    plug :put_root_layout, html: {RefmdWeb.Layouts, :root}
    plug :protect_from_forgery
    plug :put_secure_browser_headers
    plug :load_from_session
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
    plug :load_from_session
    plug RefmdWeb.Plugs.ApiUser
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

    # OpenID Connect sign-in; the other strategies use LoginController.
    auth_routes(AuthController, Refmd.Accounts.User,
      path: "/auth",
      strategy_router_plug: RefmdWeb.Plugs.StrategyGate
    )
  end

  # Published pages: plaintext documents without scripts (docs/sync.md,
  # section 8.4). Operators serve them from a separate origin.
  scope "/p", RefmdWeb do
    get "/:slug", PublicationController, :show
  end

  # Guests have no account; they authenticate with the share link's access
  # token.
  pipeline :public_api do
    plug :accepts, ["json"]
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

  scope "/api", RefmdWeb do
    pipe_through :api

    post "/socket-token", ApiController, :socket_token
    post "/sign-out-everywhere", ApiController, :sign_out_everywhere
    get "/account/auth", ApiController, :auth_methods
    post "/account/password", ApiController, :set_password

    post "/publications", PublicationController, :publish
    post "/publications/withdraw", PublicationController, :withdraw
    post "/publications/status", PublicationController, :status

    put "/workspaces/:workspace/attachments/:attachment/chunks/:index",
        AttachmentController,
        :put_chunk

    get "/workspaces/:workspace/attachments/:attachment/chunks/:index",
        AttachmentController,
        :get_chunk

    get "/accounts", ApiController, :lookup_account
    get "/invitations", ApiController, :invitations
    post "/invitations", ApiController, :invite
  end

  # Enable LiveDashboard and Swoosh mailbox preview in development
  if Application.compile_env(:refmd, :dev_routes) do
    # If you want to use the LiveDashboard in production, you should put
    # it behind authentication and allow only admins to access it.
    # If your application does not have an admins-only section yet,
    # you can use Plug.BasicAuth to set up some basic authentication
    # as long as you are also using SSL (which you should anyway).
    import Phoenix.LiveDashboard.Router

    scope "/dev" do
      pipe_through :browser

      live_dashboard "/dashboard", metrics: RefmdWeb.Telemetry
      forward "/mailbox", Plug.Swoosh.MailboxPreview
    end
  end

  pipeline :attesto_phoenix_config do
    plug AttestoPhoenix.Plug.PutConfig, otp_app: :refmd
  end

  use AttestoPhoenix.Router

  scope "/" do
    attesto_routes(pipeline: :attesto_phoenix_config)
  end

  # Deep links to workspaces and documents (`/:workspace`, `/:workspace/:document`).
  # Matched last so all server routes take precedence, and validated in
  # `PageController` to reject unknown paths (like `/.env`) with 404.
  scope "/", RefmdWeb do
    pipe_through [:browser, :client]

    get "/:workspace", PageController, :workspace
    get "/:workspace/:document", PageController, :document
  end
end
