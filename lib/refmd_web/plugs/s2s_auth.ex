defmodule RefmdWeb.Plugs.S2sAuth do
  @moduledoc """
  Authenticates inbound server-to-server (`/_refmd/federation/v1/*`) requests
  signed with FIPS 204 ML-DSA-87 (`ctx = "refmd.v1.s2s-request"`).

  Verifies:
  1. Federation is enabled (`Refmd.Federation.Config.enabled?/0`).
  2. `Authorization: Refmd-S2S origin="...",key_id="...",ts="...",nonce="...",sig="..."`
     parses cleanly with canonical parameters.
  3. `origin` is permitted by allowlist/denylist and is not self.
  4. `ts` is within ±5 minutes of `Refmd.Clock.now_ms()`.
  5. `(origin, nonce)` has not been seen within the ±5-minute replay window
     (bounded ETS cache).
  6. `origin`'s ML-DSA-87 public key for `key_id` is resolved and TOFU-pinned
     via `Refmd.Federation.ServerKeyStore.fetch_remote_key/2`.
  7. Signature verifies over `(key_id, origin, self_server_name, method,
     raw_path_and_query, ts, nonce, raw_body)`.
  """

  @behaviour Plug

  import Plug.Conn

  alias Refmd.Federation.{Config, ServerKeyStore}
  alias Refmd.Protocol

  @nonce_table :refmd_s2s_nonces
  @clock_skew_ms 5 * 60 * 1000
  @max_nonces 100_000

  @impl true
  def init(opts), do: opts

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

  @doc "Clears the in-memory S2S nonce replay table (for tests)."
  def clear_nonces do
    ensure_nonce_table()
    :ets.delete_all_objects(@nonce_table)
    :ok
  end

  defp authenticate(conn) do
    now_ms = Refmd.Clock.now_ms()
    destination = Config.server_name()
    raw_body = conn.private[:refmd_raw_body] || ""

    raw_path_and_query =
      if conn.query_string == "",
        do: conn.request_path,
        else: conn.request_path <> "?" <> conn.query_string

    with [auth_header] <- get_req_header(conn, "authorization"),
         {:ok, %{origin: origin, key_id: key_id, ts: ts, nonce: nonce, sig: sig}} <-
           parse_auth_header(auth_header),
         true <- Config.peer_allowed?(origin),
         true <- abs(now_ms - ts) <= @clock_skew_ms,
         :ok <- check_not_replayed(origin, nonce, now_ms),
         {:ok, public_key} <- ServerKeyStore.fetch_remote_key(origin, key_id),
         :ok <-
           Protocol.s2s_verify_request(
             public_key,
             key_id,
             origin,
             destination,
             conn.method,
             raw_path_and_query,
             ts,
             nonce,
             raw_body,
             sig
           ),
         :ok <- record_nonce(origin, nonce, now_ms) do
      assign(conn, :s2s_origin, origin)
    else
      {:error, :replayed} ->
        unauthorized(conn, "replayed")

      _ ->
        unauthorized(conn, "unauthorized")
    end
  end

  defp parse_auth_header("Refmd-S2S " <> rest) do
    params =
      Regex.scan(~r/([a-z_]+)="([^"]*)"/, rest)
      |> Map.new(fn [_, k, v] -> {k, v} end)

    with %{
           "origin" => origin,
           "key_id" => key_id,
           "ts" => ts_str,
           "nonce" => nonce_b64,
           "sig" => sig_b64
         } <-
           params,
         true <- map_size(params) == 5,
         {ts, ""} when ts > 0 <- Integer.parse(ts_str),
         {:ok, <<_::128>> = nonce} <- Base.url_decode64(nonce_b64, padding: false),
         {:ok, sig} when byte_size(sig) > 0 <- Base.url_decode64(sig_b64, padding: false) do
      {:ok,
       %{
         origin: String.downcase(origin),
         key_id: key_id,
         ts: ts,
         nonce: nonce,
         sig: sig
       }}
    else
      _ -> {:error, :malformed_header}
    end
  end

  defp parse_auth_header(_), do: {:error, :malformed_header}

  defp check_not_replayed(origin, nonce, now_ms) do
    ensure_nonce_table()

    case :ets.lookup(@nonce_table, {origin, nonce}) do
      [{_, expires_ms}] when expires_ms > now_ms -> {:error, :replayed}
      _ -> :ok
    end
  end

  defp record_nonce(origin, nonce, now_ms) do
    ensure_nonce_table()

    if :ets.info(@nonce_table, :size) >= @max_nonces do
      # Evict expired nonces; if still full, reset oldest window.
      :ets.select_delete(@nonce_table, [{{:_, :"$1"}, [{:<, :"$1", now_ms}], [true]}])

      if :ets.info(@nonce_table, :size) >= @max_nonces do
        :ets.delete_all_objects(@nonce_table)
      end
    end

    expires_ms = now_ms + 2 * @clock_skew_ms

    if :ets.insert_new(@nonce_table, {{origin, nonce}, expires_ms}) do
      :ok
    else
      case :ets.lookup(@nonce_table, {origin, nonce}) do
        [{_, prev_exp}] when prev_exp <= now_ms ->
          :ets.insert(@nonce_table, {{origin, nonce}, expires_ms})
          :ok

        _ ->
          {:error, :replayed}
      end
    end
  end

  defp unauthorized(conn, reason) do
    conn
    |> put_resp_content_type("application/json")
    |> send_resp(401, Jason.encode!(%{error: reason}))
    |> halt()
  end

  defp ensure_nonce_table do
    if :ets.whereis(@nonce_table) == :undefined do
      try do
        :ets.new(@nonce_table, [
          :named_table,
          :public,
          :set,
          read_concurrency: true,
          write_concurrency: true
        ])
      rescue
        ArgumentError -> :ok
      end
    end
  end
end
