defmodule RefmdWeb.Plugs.StrategyGate do
  @moduledoc """
  Routes requests to external OAuth/OIDC strategies (`:oidc`, `:github`) only
  while each strategy is enabled. Other strategies are served by
  `RefmdWeb.LoginController`.
  """

  @behaviour Plug

  import Plug.Conn

  @impl true
  def init(opts), do: AshAuthentication.Phoenix.StrategyRouter.init(opts)

  @impl true
  def call(conn, opts) do
    case requested_strategy(conn) do
      strategy when strategy in [:oidc, :github] ->
        if Refmd.Accounts.Methods.enabled?(strategy) do
          AshAuthentication.Phoenix.StrategyRouter.call(conn, opts)
        else
          conn |> send_resp(404, "Not found") |> halt()
        end

      nil ->
        conn |> send_resp(404, "Not found") |> halt()
    end
  end

  defp requested_strategy(conn) do
    tail = Enum.take(conn.path_info, -2)

    cond do
      "oidc" in tail -> :oidc
      "github" in tail -> :github
      true -> nil
    end
  end
end
