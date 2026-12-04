defmodule RefmdWeb.Plugs.StrategyGate do
  @moduledoc """
  Routes requests to the OpenID Connect strategy only while it is enabled.
  Other strategies are served by `RefmdWeb.LoginController`.
  """

  @behaviour Plug

  import Plug.Conn

  @impl true
  def init(opts), do: AshAuthentication.Phoenix.StrategyRouter.init(opts)

  @impl true
  def call(conn, opts) do
    if oidc_request?(conn) and Refmd.Accounts.Methods.enabled?(:oidc) do
      AshAuthentication.Phoenix.StrategyRouter.call(conn, opts)
    else
      conn |> send_resp(404, "Not found") |> halt()
    end
  end

  defp oidc_request?(conn), do: Enum.take(conn.path_info, -2) |> Enum.member?("oidc")
end
