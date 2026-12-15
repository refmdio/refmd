defmodule RefmdWeb.Plugs.Health do
  @moduledoc """
  Lightweight liveness (`/healthz`) and readiness (`/readyz`) endpoints.

  Mounted before `HostGuard` and `Plug.SSL` so internal container orchestrator
  probes hitting the Pod IP over plain HTTP always succeed.

  `/readyz` queries PostgreSQL (`SELECT 1`) and is restricted to loopback and
  private network peers unless `config :refmd, :public_readyz, true` is set,
  preventing public internet callers from using readiness checks to load the
  database.
  """

  @behaviour Plug

  import Plug.Conn

  alias RefmdWeb.Plugs.TrustedProxy

  @impl true
  def init(opts), do: opts

  @impl true
  def call(%Plug.Conn{method: method, path_info: ["healthz"]} = conn, _opts)
      when method in ["GET", "HEAD"] do
    body = if method == "HEAD", do: "", else: "ok\n"

    conn
    |> put_resp_header("cache-control", "no-store")
    |> put_resp_content_type("text/plain")
    |> send_resp(200, body)
    |> halt()
  end

  def call(%Plug.Conn{method: method, path_info: ["readyz"]} = conn, _opts)
      when method in ["GET", "HEAD"] do
    if allowed_readyz?(conn) do
      case check_database() do
        :ok ->
          body = if method == "HEAD", do: "", else: "ok\n"

          conn
          |> put_resp_header("cache-control", "no-store")
          |> put_resp_content_type("text/plain")
          |> send_resp(200, body)
          |> halt()

        :error ->
          body = if method == "HEAD", do: "", else: "unavailable\n"

          conn
          |> put_resp_header("cache-control", "no-store")
          |> put_resp_content_type("text/plain")
          |> send_resp(503, body)
          |> halt()
      end
    else
      conn
      |> put_resp_header("cache-control", "no-store")
      |> put_resp_content_type("text/plain")
      |> send_resp(404, "Not found")
      |> halt()
    end
  end

  def call(conn, _opts), do: conn

  defp allowed_readyz?(conn) do
    Application.get_env(:refmd, :public_readyz, false) or TrustedProxy.private_peer?(conn)
  end

  defp check_database do
    case Ecto.Adapters.SQL.query(Refmd.Repo, "SELECT 1", [], timeout: 2_000, log: false) do
      {:ok, _} -> :ok
      {:error, _} -> :error
    end
  rescue
    _ -> :error
  end
end
