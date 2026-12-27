defmodule Refmd.Federation.S2sAuth do
  @moduledoc """
  Verifies inbound server-to-server (`/_refmd/federation/v1/*`) requests signed
  with FIPS 204 ML-DSA-87 (`ctx = "refmd.v1.s2s-request"`).

  Security properties enforced:
  1. Federation enabled (`Refmd.Federation.Config.enabled?/0`).
  2. Strict, unsmuggleable `Authorization: Refmd-S2S ...` header parsing
     (anchored grammar, duplicate keys rejected, canonical lowercase `origin`).
  3. Timestamp within ±5 minutes (or ±60 seconds for ephemeral presence EDUs)
     of `Refmd.Clock.now_ms()`.
  4. Multi-replica PostgreSQL replay protection (`federation_s2s_nonces` with
     atomic `INSERT ... ON CONFLICT`) and bounded ETS replay protection for
     presence EDUs.
  5. TOFU-pinned ML-DSA-87 key lookup and signature verification over exact
     `(key_id, origin, self_server_name, method, raw_path_and_query, ts, nonce, raw_body)`.
  6. Per-origin rate limiting strictly AFTER signature verification so
     unauthenticated callers spoofing `origin` cannot exhaust a peer's quota.
  """

  alias Refmd.Federation.{Config, ServerKeyStore, State}
  alias Refmd.Protocol

  @clock_skew_ms 5 * 60 * 1000
  @presence_clock_skew_ms 60 * 1000
  @origin_rate_limit {60_000, 600}
  @presence_origin_rate_limit {60_000, 2_000}

  @type request :: %{
          method: String.t(),
          raw_path_and_query: String.t(),
          auth_header: String.t(),
          raw_body: binary(),
          presence?: boolean()
        }

  @doc "Clears recorded S2S nonces in DB and ephemeral presence ETS (for tests)."
  @spec clear_nonces() :: :ok
  def clear_nonces do
    State.clear_s2s_nonces()
  end

  @doc "Authenticates an inbound signed S2S request and returns `{:ok, origin}`."
  @spec authenticate(request()) ::
          {:ok, String.t()}
          | {:error, :federation_disabled | :replayed | :rate_limited | :unauthorized}
  def authenticate(%{
        method: method,
        raw_path_and_query: raw_path_and_query,
        auth_header: auth_header,
        raw_body: raw_body,
        presence?: presence?
      }) do
    if not Config.enabled?() do
      {:error, :federation_disabled}
    else
      verify_signed(method, raw_path_and_query, auth_header, raw_body, presence?)
    end
  end

  defp verify_signed(method, raw_path_and_query, auth_header, raw_body, presence?) do
    now_ms = Refmd.Clock.now_ms()
    destination = Config.server_name()
    skew_ms = if presence?, do: @presence_clock_skew_ms, else: @clock_skew_ms

    with {:ok, %{origin: origin, key_id: key_id, ts: ts, nonce: nonce, sig: sig}} <-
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
             method,
             raw_path_and_query,
             ts,
             nonce,
             raw_body,
             sig
           ),
         :ok <- check_origin_rate_limit(origin, presence?),
         :ok <- record_nonce(origin, nonce, now_ms, presence?) do
      {:ok, origin}
    else
      {:error, :rate_limited} -> {:error, :rate_limited}
      {:error, :replayed} -> {:error, :replayed}
      _ -> {:error, :unauthorized}
    end
  end

  @doc false
  def parse_auth_header("Refmd-S2S " <> rest) do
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

  def parse_auth_header(_), do: {:error, :malformed_header}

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

  defp check_not_replayed(origin, nonce, now_ms, true) do
    if State.presence_nonce_replayed?(origin, nonce, now_ms),
      do: {:error, :replayed},
      else: :ok
  end

  defp check_not_replayed(origin, nonce, now_ms, false) do
    if State.s2s_nonce_replayed?(origin, nonce, now_ms),
      do: {:error, :replayed},
      else: :ok
  end

  defp record_nonce(origin, nonce, now_ms, true) do
    State.record_presence_nonce(
      origin,
      nonce,
      now_ms + 2 * @presence_clock_skew_ms,
      now_ms
    )
  end

  defp record_nonce(origin, nonce, now_ms, false) do
    State.record_s2s_nonce(origin, nonce, now_ms + 2 * @clock_skew_ms, now_ms)
  end
end
