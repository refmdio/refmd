defmodule RefmdWeb.Plugs.Ingress do
  @moduledoc """
  Pre-endpoint ingress pipeline executed before `Phoenix.Endpoint`'s
  `:socket_dispatch` so WebSocket upgrades (`/socket/websocket`,
  `/guest_socket/websocket`) pass through `TrustedProxy`, `Health`,
  `HostGuard`, and `Plug.SSL` just like HTTP routes.
  """

  use Plug.Builder, init_mode: Phoenix.plug_init_mode()

  plug RefmdWeb.Plugs.TrustedProxy
  plug RefmdWeb.Plugs.Health
  plug RefmdWeb.Plugs.HostGuard

  if Application.compile_env(:refmd, :force_ssl, false) do
    plug Plug.SSL,
      host: nil,
      rewrite_on: [],
      exclude: [hosts: ["localhost", "127.0.0.1", "[::1]", "::1"]]
  end

  defmacro __before_compile__(_env) do
    quote do
      defoverridable call: 2

      def call(conn, opts) do
        conn = RefmdWeb.Plugs.Ingress.call(conn, [])
        if conn.halted, do: conn, else: super(conn, opts)
      end
    end
  end
end
