defmodule RefmdWeb.Plugs.Isolation do
  @moduledoc """
  Makes the web client's origin cross-origin isolated, which the browser
  requires before it gives the client `SharedArrayBuffer`: plugin workers
  wait on shared memory while the page answers their host calls
  (`docs/plugins.md`). Every response, including the client's scripts,
  workers, WebAssembly, and fonts, embeds only same-origin resources
  (`Cross-Origin-Embedder-Policy: require-corp`) and may be loaded only by
  this origin (`Cross-Origin-Resource-Policy: same-origin`).

  Published pages are left out: they are read on their own, may show images
  from other sites, and are served from a separate origin when one is
  configured.
  """

  @behaviour Plug

  import Plug.Conn

  @impl true
  def init(opts), do: opts

  @impl true
  def call(%Plug.Conn{path_info: [first | _]} = conn, _opts)
      when first in [
             "p",
             "login",
             "register",
             "logout",
             "auth",
             "oauth",
             ".well-known",
             "_refmd",
             "healthz",
             "readyz"
           ],
      do: conn

  def call(conn, _opts) do
    conn
    |> put_resp_header("cross-origin-embedder-policy", "require-corp")
    |> put_resp_header("cross-origin-resource-policy", "same-origin")
  end
end
