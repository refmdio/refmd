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

  @doc """
  Sets the policy header. `form_targets` are further origins that a form's
  submission may lead to: browsers apply `form-action` to every redirect
  that follows the submission, as from the consent page through the
  authorization endpoint to a native client's loopback address.
  """
  def apply_policy(conn, form_targets \\ []) do
    development? = RefmdWeb.Endpoint.config(:code_reloader) == true

    policy =
      Enum.join(
        [
          "default-src 'none'",
          "script-src 'none'",
          "style-src 'self'",
          "font-src 'self'",
          "img-src 'self' data:",
          # Phoenix's live reload frame in development.
          if(development?, do: "frame-src 'self'", else: "frame-src 'none'"),
          Enum.join(["form-action 'self'" | form_targets], " "),
          "base-uri 'none'",
          "frame-ancestors 'none'"
        ],
        "; "
      )

    put_resp_header(conn, "content-security-policy", policy)
  end
end
