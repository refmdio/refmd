defmodule RefmdWeb.Plugs.S2sAuth do
  @moduledoc """
  Authenticates inbound server-to-server (`/_refmd/federation/v1/*`) requests
  signed with FIPS 204 ML-DSA-87 (`ctx = "refmd.v1.s2s-request"`).

  Security properties enforced:
  1. Federation enabled (`Refmd.Federation.Config.enabled?/0`).
  2. Strict, unsmuggleable `Authorization: Refmd-S2S ...` header parsing
     (anchored grammar, duplicate keys rejected, canonical lowercase `origin`).
  3. Per-origin rate limiting before outbound key fetches.
  4. Strict body integrity on body-bearing methods (`POST`/`PUT`/`PATCH`/`DELETE`):
     requires `Content-Type: application/json`, rejects `multipart/*`,
     `application/x-www-form-urlencoded`, `_method` overrides, and fails closed
     if `conn.private[:refmd_raw_body]` was not captured for a non-empty request.
  5. Timestamp within ±5 minutes of `Refmd.Clock.now_ms()`.
  6. Multi-replica PostgreSQL replay protection (`federation_s2s_nonces` with
     atomic `INSERT ... ON CONFLICT DO NOTHING`), immune to ETS wipe DoS and
     multi-replica replay.
  7. TOFU-pinned ML-DSA-87 key lookup and signature verification over exact
     `(key_id, origin, self_server_name, method, raw_path_and_query, ts, nonce, raw_body)`.
  """

  @behaviour Plug

  import Ecto.Query
  import Plug.Conn

  alias Refmd.Federation.{Config, ServerKeyStore}
  alias Refmd.{Protocol, Repo}

  @clock_skew_ms 5 * 60 * 1000
  @presence_clock_skew_ms 60 * 1000
  @origin_rate_limit {60_000, 600}
  @presence_origin_rate_limit {60_000, 2_000}
  @body_methods ["POST", "PUT", "PATCH", "DELETE"]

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

  @doc "Clears recorded S2S nonces in DB and ephemeral presence ETS (for tests)."
  def clear_nonces do
    from(n in "federation_s2s_nonces") |> Repo.delete_all()
    Refmd.Federation.State.clear_presence_nonces()
    :ok
  end

  defp presence_request?(%Plug.Conn{
         method: "PUT",
         path_info: ["_refmd", "federation", "v1", "presence"]
       }),
       do: true

  defp presence_request?(_conn), do: false

  defp authenticate(conn) do
    now_ms = Refmd.Clock.now_ms()
    destination = Config.server_name()
    presence? = presence_request?(conn)

    raw_path_and_query =
      if conn.query_string == "",
        do: conn.request_path,
        else: conn.request_path <> "?" <> conn.query_string

    skew_ms = if presence?, do: @presence_clock_skew_ms, else: @clock_skew_ms

    with :ok <- check_body_integrity(conn),
         {:ok, raw_body} <- extract_raw_body(conn),
         [auth_header] <- get_req_header(conn, "authorization"),
         {:ok, %{origin: origin, key_id: key_id, ts: ts, nonce: nonce, sig: sig}} <-
           parse_auth_header(auth_header),
         true <- Config.peer_allowed?(origin),
         true <- abs(now_ms - ts) <= skew_ms,
         :ok <- check_not_replayed(origin, nonce, now_ms, presence?),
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
         # Per-origin rate limiting runs strictly AFTER ML-DSA-87 signature
         # verification so unauthenticated callers spoofing `origin` cannot
         # exhaust a legitimate peer's quota.
         :ok <- check_origin_rate_limit(origin, presence?),
         :ok <- record_nonce(origin, nonce, now_ms, presence?) do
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
        # Fail closed if body headers were present but RawBodyReader never ran
        # (e.g., multipart/form-data or unparsed content-type).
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

  defp parse_auth_header("Refmd-S2S " <> rest) do
    parts = String.split(rest, ",")

    parsed =
      Enum.reduce_while(parts, {:ok, %{}}, fn part, {:ok, acc} ->
        trimmed = String.trim(part)

        case Regex.run(~r/\A([a-z_]+)="([^"]*)"\z/, trimmed) do
          [_, key, value] ->
            if Map.has_key?(acc, key) do
              {:halt, {:error, :duplicate_param}}
            else
              {:cont, {:ok, Map.put(acc, key, value)}}
            end

          _ ->
            {:halt, {:error, :malformed_header}}
        end
      end)

    with {:ok,
          %{
            "origin" => origin,
            "key_id" => key_id,
            "ts" => ts_str,
            "nonce" => nonce_b64,
            "sig" => sig_b64
          } = params} <- parsed,
         true <- map_size(params) == 5,
         true <- origin == String.downcase(origin),
         {ts, ""} when ts > 0 <- Integer.parse(ts_str),
         {:ok, <<_::128>> = nonce} <- Base.url_decode64(nonce_b64, padding: false),
         {:ok, sig} when byte_size(sig) > 0 <- Base.url_decode64(sig_b64, padding: false) do
      {:ok,
       %{
         origin: origin,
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

  defp check_origin_rate_limit(origin, true) do
    {scale, limit} = @presence_origin_rate_limit

    case Refmd.RateLimit.hit("s2s:presence:origin:" <> origin, scale, limit) do
      {:allow, _} -> :ok
      {:deny, _} -> {:error, :rate_limited}
    end
  end

  defp check_origin_rate_limit(origin, false) do
    {scale, limit} = @origin_rate_limit

    case Refmd.RateLimit.hit("s2s:origin:" <> origin, scale, limit) do
      {:allow, _} -> :ok
      {:deny, _} -> {:error, :rate_limited}
    end
  end

  # Ephemeral presence EDUs use bounded supervised ETS for replay protection so
  # high-frequency cursor relays perform zero PostgreSQL writes.
  defp check_not_replayed(origin, nonce, now_ms, true) do
    if Refmd.Federation.State.presence_nonce_replayed?(origin, nonce, now_ms),
      do: {:error, :replayed},
      else: :ok
  end

  defp check_not_replayed(origin, nonce, now_ms, false) do
    now_dt = DateTime.from_unix!(now_ms, :millisecond)

    exists? =
      from(n in "federation_s2s_nonces",
        where: n.origin == ^origin and n.nonce == ^nonce and n.expires_at > ^now_dt,
        select: 1,
        limit: 1
      )
      |> Repo.exists?()

    if exists?, do: {:error, :replayed}, else: :ok
  end

  defp record_nonce(origin, nonce, now_ms, true) do
    Refmd.Federation.State.record_presence_nonce(
      origin,
      nonce,
      now_ms + 2 * @presence_clock_skew_ms,
      now_ms
    )
  end

  defp record_nonce(origin, nonce, now_ms, false) do
    now_dt = DateTime.from_unix!(now_ms, :millisecond)
    expires_at = DateTime.from_unix!(now_ms + 2 * @clock_skew_ms, :millisecond)

    %{rows: rows} =
      Repo.query!(
        """
        INSERT INTO federation_s2s_nonces (origin, nonce, expires_at)
        VALUES ($1, $2, $3)
        ON CONFLICT (origin, nonce) DO UPDATE
          SET expires_at = EXCLUDED.expires_at
          WHERE federation_s2s_nonces.expires_at <= $4
        RETURNING 1
        """,
        [origin, nonce, expires_at, now_dt]
      )

    if rows == [], do: {:error, :replayed}, else: :ok
  end

  defp unauthorized(conn, reason) do
    conn
    |> put_resp_content_type("application/json")
    |> send_resp(401, Jason.encode!(%{error: reason}))
    |> halt()
  end
end
