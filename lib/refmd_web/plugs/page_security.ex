defmodule RefmdWeb.Plugs.PageSecurity do
  @moduledoc """
  A content security policy for the server's own pages, such as login and
  consent: scripts and styles from the server only, plus inline scripts that
  carry the response's nonce, and no framing.
  """

  @behaviour Plug

  import Plug.Conn

  @impl true
  def init(opts), do: opts

  @impl true
  def call(conn, _opts), do: apply_policy(conn)

  @doc "Assigns a nonce to `conn` and sets the policy header."
  def apply_policy(conn) do
    nonce = :crypto.strong_rand_bytes(18) |> Base.encode64()

    policy =
      Enum.join(
        [
          "default-src 'self'",
          "script-src 'self' 'nonce-#{nonce}'",
          "style-src 'self' 'unsafe-inline'",
          "img-src 'self' data:",
          "connect-src 'self'",
          "object-src 'none'",
          "base-uri 'none'",
          "frame-ancestors 'none'"
        ],
        "; "
      )

    conn
    |> assign(:csp_nonce, nonce)
    |> put_resp_header("content-security-policy", policy)
  end
end
