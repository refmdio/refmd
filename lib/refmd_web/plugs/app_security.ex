defmodule RefmdWeb.Plugs.AppSecurity do
  @moduledoc """
  The content security policy of the pages that load the web client, `/` and
  `/s/*`. The client renders everything itself, so the pages run only the
  server's own scripts and WebAssembly, contact only the server, and cannot
  be framed. A link in a document therefore cannot run script in this origin,
  where the client's keys live.

  With code reloading in development, Rekindle's development runtime, which
  uses inline styles, is allowed as well.
  """

  @behaviour Plug

  import Plug.Conn

  @impl true
  def init(opts), do: opts

  @impl true
  def call(conn, _opts) do
    origin = if conn.port in [80, 443], do: conn.host, else: "#{conn.host}:#{conn.port}"

    sockets =
      if conn.scheme == :https,
        do: "wss://#{origin}",
        else: "ws://#{origin} wss://#{origin}"

    development? = RefmdWeb.Endpoint.config(:code_reloader) == true

    policy =
      Enum.join(
        [
          "default-src 'none'",
          "script-src 'self' 'wasm-unsafe-eval'",
          "worker-src 'self'",
          "connect-src 'self' #{sockets}",
          if(development?, do: "style-src 'self' 'unsafe-inline'", else: "style-src 'self'"),
          "img-src 'self' data: blob:",
          "font-src 'self' data:",
          "manifest-src 'self'",
          # Phoenix's live reload frame in development.
          if(development?, do: "frame-src 'self'", else: "frame-src 'none'"),
          "base-uri 'none'",
          "form-action 'self'",
          "frame-ancestors 'none'"
        ],
        "; "
      )

    conn
    |> put_resp_header("content-security-policy", policy)
    |> put_resp_header("cross-origin-opener-policy", "same-origin")
    |> put_resp_header("referrer-policy", "no-referrer")
  end
end
