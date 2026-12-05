defmodule RefmdWeb.Plugs.PageSecurity do
  @moduledoc """
  The content security policy of the server's own pages, such as sign-in and
  consent: they run no scripts at all, take styles and images from the server
  only, submit forms only to the server, and cannot be framed.
  """

  @behaviour Plug

  import Plug.Conn

  @impl true
  def init(opts), do: opts

  @impl true
  def call(conn, _opts), do: apply_policy(conn)

  @doc "Sets the policy header."
  def apply_policy(conn) do
    policy =
      Enum.join(
        [
          "default-src 'none'",
          "script-src 'none'",
          "style-src 'self'",
          "img-src 'self' data:",
          "form-action 'self'",
          "base-uri 'none'",
          "frame-ancestors 'none'"
        ],
        "; "
      )

    put_resp_header(conn, "content-security-policy", policy)
  end
end
