defmodule RefmdWeb.Plugs.AppSecurity do
  @moduledoc """
  The content security policy of the pages that load the web client, `/` and
  `/s/*`. The client renders everything itself, so the pages run only the
  server's own scripts and WebAssembly, load images only from same-origin or
  local data/blob URLs, and cannot be framed. A link in a document therefore
  cannot run script in this origin, where the client's keys live.

  `connect-src` allows `https:` so the web client can install and update
  plugins/themes from HTTPS URLs and run plugin `network.fetch` calls to
  CORS-enabled external origins under the capability model (`docs/plugins.md`,
  threat model C10).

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

    relay_connect =
      case RefmdWeb.GitRelay.Policy.external_url() do
        url when is_binary(url) ->
          case URI.parse(url) do
            %URI{scheme: scheme, host: host, port: port}
            when scheme in ["ws", "wss"] and is_binary(host) ->
              port_part = if port in [nil, 80, 443], do: "", else: ":#{port}"
              " #{scheme}://#{host}#{port_part}"

            _ ->
              ""
          end

        _ ->
          ""
      end

    development? = RefmdWeb.Endpoint.config(:code_reloader) == true

    policy =
      Enum.join(
        [
          "default-src 'none'",
          "script-src 'self' 'wasm-unsafe-eval'",
          "worker-src 'self'",
          "connect-src 'self' https: #{sockets}#{relay_connect}",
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
