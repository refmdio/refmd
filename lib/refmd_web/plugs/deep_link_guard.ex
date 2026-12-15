defmodule RefmdWeb.Plugs.DeepLinkGuard do
  @moduledoc """
  Rejects unknown 1- or 2-segment paths that fall through to the trailing
  `/:workspace` and `/:workspace/:document` SPA routes with `404` *before*
  `:browser`'s `accepts(["html"])` plug can turn them into `406 Not Acceptable`
  for JSON/API callers.
  """

  @behaviour Plug

  import Plug.Conn

  # Base64url-unpadded encoding of a 16-byte protocol Id is always 22 chars.
  @id_pattern ~r/\A[A-Za-z0-9_-]{22}\z/

  @impl true
  def init(opts), do: opts

  @impl true
  def call(%Plug.Conn{path_info: segments} = conn, _opts) do
    if segments != [] and Enum.all?(segments, &Regex.match?(@id_pattern, &1)) do
      conn
    else
      send_not_found(conn)
    end
  end

  defp send_not_found(conn) do
    accept = conn |> get_req_header("accept") |> Enum.join(",") |> String.downcase()

    if String.contains?(accept, "application/json") and not String.contains?(accept, "text/html") do
      conn
      |> put_resp_content_type("application/json")
      |> send_resp(404, ~s({"errors":{"detail":"Not Found"}}))
      |> halt()
    else
      conn
      |> put_resp_content_type("text/plain")
      |> send_resp(404, "Not found")
      |> halt()
    end
  end
end
