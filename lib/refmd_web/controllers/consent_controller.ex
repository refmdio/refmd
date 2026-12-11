defmodule RefmdWeb.ConsentController do
  @moduledoc """
  The consent page of the OAuth authorization server: the signed-in user
  approves or denies a native or command-line client's request.
  """

  use RefmdWeb, :controller

  @clients %{
    "refmd-desktop" => "RefMD for desktop",
    "refmd-cli" => "the RefMD command line"
  }

  @doc "Renders the consent page for the authorization request in `conn`."
  def ask(conn, digest) do
    params = URI.decode_query(conn.query_string)
    redirect = URI.parse(params["redirect_uri"] || "")

    # The authorization endpoint does not run the browser pipeline, so the
    # page sets up CSRF protection itself; otherwise the form's token would
    # never reach the session.
    conn =
      conn
      |> fetch_session()
      |> AshAuthentication.Plug.Helpers.retrieve_from_session(:refmd)

    email =
      case conn.assigns[:current_user] do
        %Refmd.Accounts.User{email: email} -> to_string(email)
        _ -> nil
      end

    conn
    |> Phoenix.Controller.protect_from_forgery([])
    |> put_format("html")
    |> Phoenix.Controller.fetch_flash()
    |> put_layout(false)
    |> put_root_layout(html: {RefmdWeb.Layouts, :page_root})
    |> put_view(html: RefmdWeb.ConsentHTML)
    |> put_secure_browser_headers()
    |> RefmdWeb.Plugs.PageSecurity.apply_policy(loopback_origin(redirect))
    |> assign(:locale, Gettext.get_locale(RefmdWeb.Gettext))
    |> render(:ask,
      page_title: gettext("Allow access"),
      client: Map.get(@clients, params["client_id"], params["client_id"] || ""),
      email: email,
      port: redirect.port,
      digest: digest,
      return_to: conn.request_path <> "?" <> conn.query_string
    )
    |> halt()
  end

  # The origin of a native client's loopback redirect, which the decision's
  # redirects end at; the authorization server accepts only loopback
  # addresses for these clients.
  defp loopback_origin(%URI{scheme: "http", host: host, port: port})
       when host in ["127.0.0.1", "::1", "localhost"] and is_integer(port) do
    host = if String.contains?(host, ":"), do: "[#{host}]", else: host
    ["http://#{host}:#{port}"]
  end

  defp loopback_origin(_), do: []

  @doc "Records the user's decision and returns to the authorization request."
  def decide(conn, %{"digest" => digest, "decision" => decision, "return_to" => return_to})
      when decision in ["approve", "deny"] do
    if String.starts_with?(return_to, "/oauth/authorize?") and
         Refmd.AuthZ.ConsentPolicy.digest_of(URI.parse(return_to).query || "") == digest do
      conn
      |> put_session(:oauth_consent, %{
        "digest" => digest,
        "decision" => decision,
        "at" => System.system_time(:second)
      })
      |> redirect(to: return_to)
    else
      conn |> put_status(400) |> text("Invalid request")
    end
  end

  def decide(conn, _params), do: conn |> put_status(400) |> text("Invalid request")
end
