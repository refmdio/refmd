defmodule RefmdWeb.Plugs.S2sAuth do
  @moduledoc """
  HTTP Plug adapter authenticating inbound server-to-server
  (`/_refmd/federation/v1/*`) requests via `Refmd.Federation.S2sAuth`.

  Enforces HTTP framing invariants (`Content-Type: application/json` on
  body-bearing methods, rejection of `_method` overrides, and raw-body capture)
  before delegating cryptographic verification, replay protection, and
  per-origin rate limiting to `Refmd.Federation.S2sAuth`.
  """

  @behaviour Plug

  import Plug.Conn

  alias Refmd.Federation.{Config, S2sAuth}

  @body_methods ["POST", "PUT", "PATCH", "DELETE"]

  @impl true
  def init(opts), do: opts

  @doc "Clears recorded S2S nonces in DB and ephemeral presence ETS (for tests)."
  defdelegate clear_nonces(), to: S2sAuth

  @impl true
  def call(conn, _opts) do
    if not Config.enabled?() do
      conn
      |> put_resp_content_type("application/json")
      |> send_resp(404, ~s({"error":"federation_disabled"}))
      |> halt()
    else
      authenticate(conn)
    end
  end

  defp presence_request?(%Plug.Conn{
         method: "PUT",
         path_info: ["_refmd", "federation", "v1", "presence"]
       }),
       do: true

  defp presence_request?(_conn), do: false

  defp authenticate(conn) do
    raw_path_and_query =
      if conn.query_string == "",
        do: conn.request_path,
        else: conn.request_path <> "?" <> conn.query_string

    with :ok <- check_body_integrity(conn),
         {:ok, raw_body} <- extract_raw_body(conn),
         [auth_header] <- get_req_header(conn, "authorization"),
         {:ok, origin} <-
           S2sAuth.authenticate(%{
             method: conn.method,
             raw_path_and_query: raw_path_and_query,
             auth_header: auth_header,
             raw_body: raw_body,
             presence?: presence_request?(conn)
           }) do
      assign(conn, :s2s_origin, origin)
    else
      {:error, :unsupported_media_type} ->
        conn
        |> put_resp_content_type("application/json")
        |> send_resp(415, ~s({"error":"unsupported_media_type"}))
        |> halt()

      {:error, :rate_limited} ->
        conn
        |> put_resp_content_type("application/json")
        |> send_resp(429, ~s({"error":"rate_limited"}))
        |> halt()

      {:error, :replayed} ->
        unauthorized(conn, "replayed")

      _ ->
        unauthorized(conn, "unauthorized")
    end
  end

  defp check_body_integrity(conn) do
    cond do
      Map.has_key?(conn.params, "_method") ->
        {:error, :unsupported_media_type}

      conn.method in @body_methods ->
        case get_req_header(conn, "content-type") do
          [ct] ->
            media =
              ct |> String.split(";", parts: 2) |> hd() |> String.trim() |> String.downcase()

            if media == "application/json", do: :ok, else: {:error, :unsupported_media_type}

          _ ->
            if has_body_headers?(conn), do: {:error, :unsupported_media_type}, else: :ok
        end

      true ->
        if has_body_headers?(conn), do: {:error, :unsupported_media_type}, else: :ok
    end
  end

  defp extract_raw_body(conn) do
    case Map.fetch(conn.private, :refmd_raw_body) do
      {:ok, raw} when is_binary(raw) ->
        {:ok, raw}

      :error ->
        if has_body_headers?(conn) do
          {:error, :unsupported_media_type}
        else
          {:ok, ""}
        end
    end
  end

  defp has_body_headers?(conn) do
    content_length? =
      case get_req_header(conn, "content-length") do
        [len] ->
          case Integer.parse(String.trim(len)) do
            {n, ""} -> n > 0
            _ -> true
          end

        [] ->
          false

        _ ->
          true
      end

    transfer_encoding? = get_req_header(conn, "transfer-encoding") != []
    content_length? or transfer_encoding?
  end

  defp unauthorized(conn, reason) do
    conn
    |> put_resp_content_type("application/json")
    |> send_resp(401, JSON.encode!(%{error: reason}))
    |> halt()
  end
end
