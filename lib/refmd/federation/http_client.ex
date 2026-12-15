defmodule Refmd.Federation.HttpClient do
  @moduledoc """
  SSRF-hardened outbound HTTP client for Matrix-style S2S federation.

  Built on `Attesto.OutboundTarget` + `Attesto.PinnedHTTP` so every outbound
  connection:
  - Screens all A and AAAA DNS answers against IANA non-public ranges (no
    DNS-rebinding TOCTOU; connects directly to the pinned IP while keeping the
    original hostname for TLS SNI, certificate verification, and `Host`).
  - Never follows HTTP redirects.
  - Enforces strict absolute deadlines and streaming response body limits.
  - Resolves at most one `.well-known/refmd/server` delegation hop with a
    bounded ETS cache, rejecting IP literals, non-standard privileged ports,
    trailing dots, and userinfo.
  - Enforces a global outbound concurrency semaphore and per-domain circuit
    breaker.
  """

  alias Refmd.Federation.{Config, ServerKeyStore}
  alias Refmd.Protocol

  @well_known_table :refmd_federation_well_known
  @circuit_table :refmd_federation_circuits
  @semaphore_table :refmd_federation_semaphore

  @max_well_known_entries 2_048
  @well_known_positive_ttl_ms 60 * 60 * 1000
  @well_known_negative_ttl_ms 5 * 60 * 1000
  @circuit_failure_threshold 5
  @max_concurrent_requests 32

  @doc "Performs an unsigned GET request (used for `.well-known` and `/_refmd/key/v1/server`)."
  @spec unsigned_get(String.t(), String.t(), keyword()) ::
          {:ok, %{status: non_neg_integer(), headers: list(), body: binary()}} | {:error, term()}
  def unsigned_get(server_name, path_and_query, opts \\ []) do
    with :ok <- check_destination(server_name),
         {:ok, target_authority} <- resolve_server_target(server_name, opts) do
      do_request(:get, server_name, target_authority, path_and_query, [], nil, opts)
    end
  end

  @doc "Performs an ML-DSA-87 signed S2S HTTP request (`GET`, `POST`, `PUT`, `DELETE`)."
  @spec signed_request(atom(), String.t(), String.t(), binary() | nil, keyword()) ::
          {:ok, %{status: non_neg_integer(), headers: list(), body: binary()}} | {:error, term()}
  def signed_request(method, destination, path_and_query, body \\ nil, opts \\ [])
      when method in [:get, :post, :put, :delete] and is_binary(destination) and
             is_binary(path_and_query) do
    dest = String.downcase(String.trim(destination))
    raw_body = body || ""
    method_str = method |> Atom.to_string() |> String.upcase()

    with :ok <- check_destination(dest),
         {:ok, target_authority} <- resolve_server_target(dest, opts),
         {:ok, %{key_id: key_id, seed: seed}} <- ServerKeyStore.local_active_key(),
         origin = Config.server_name(),
         ts = Refmd.Clock.now_ms(),
         nonce = :crypto.strong_rand_bytes(16),
         {:ok, sig} <-
           Protocol.s2s_sign_request(
             seed,
             key_id,
             origin,
             dest,
             method_str,
             path_and_query,
             ts,
             nonce,
             raw_body
           ) do
      auth_header = build_auth_header(origin, key_id, ts, nonce, sig)

      headers =
        [
          {"authorization", auth_header},
          {"accept", "application/json"}
        ] ++
          if(body != nil,
            do: [{"content-type", Keyword.get(opts, :content_type, "application/json")}],
            else: []
          ) ++ Keyword.get(opts, :headers, [])

      do_request(method, dest, target_authority, path_and_query, headers, body, opts)
    end
  end

  @doc "Resolves `server_name` through at most 1 `.well-known/refmd/server` hop."
  @spec resolve_server_target(String.t(), keyword()) :: {:ok, String.t()} | {:error, term()}
  def resolve_server_target(server_name, opts \\ []) when is_binary(server_name) do
    ensure_tables()
    server = String.downcase(String.trim(server_name))

    if not Protocol.validate_server_name(server) do
      {:error, :invalid_server_name}
    else
      # Explicit port skips `.well-known` per Matrix-style delegation rules.
      if String.contains?(server, ":") do
        {:ok, server}
      else
        now_ms = Refmd.Clock.now_ms()

        case :ets.lookup(@well_known_table, server) do
          [{^server, {:ok, delegated}, expires_ms}] when expires_ms > now_ms ->
            {:ok, delegated}

          [{^server, :none, expires_ms}] when expires_ms > now_ms ->
            {:ok, server}

          _ ->
            fetch_well_known(server, now_ms, opts)
        end
      end
    end
  end

  @doc "Clears in-memory `.well-known` and circuit-breaker ETS caches (used in tests)."
  def clear_caches do
    ensure_tables()
    :ets.delete_all_objects(@well_known_table)
    :ets.delete_all_objects(@circuit_table)
    :ets.delete_all_objects(@semaphore_table)
    :ok
  end

  ## Internals

  defp check_destination(server) do
    cond do
      not Config.enabled?() -> {:error, :federation_disabled}
      not Config.peer_allowed?(server) -> {:error, :peer_not_allowed}
      circuit_open?(server) -> {:error, :circuit_open}
      true -> :ok
    end
  end

  defp fetch_well_known(server, now_ms, opts) do
    # Only 1 hop; never recurses.
    result =
      do_raw_http(
        :get,
        server,
        "/.well-known/refmd/server",
        [{"accept", "application/json"}],
        nil,
        deadline_ms: min(Keyword.get(opts, :deadline_ms, 4_000), 3_000),
        body_limit: 16 * 1024
      )

    evict_well_known_if_full()

    case result do
      {:ok, %{status: 200, body: body}} ->
        case parse_well_known(body) do
          {:ok, delegated} ->
            :ets.insert(
              @well_known_table,
              {server, {:ok, delegated}, now_ms + @well_known_positive_ttl_ms}
            )

            {:ok, delegated}

          :error ->
            :ets.insert(@well_known_table, {server, :none, now_ms + @well_known_negative_ttl_ms})
            {:ok, server}
        end

      _ ->
        :ets.insert(@well_known_table, {server, :none, now_ms + @well_known_negative_ttl_ms})
        {:ok, server}
    end
  end

  defp parse_well_known(body) when is_binary(body) do
    with {:ok, %{"server" => target}} when is_binary(target) <- Jason.decode(body),
         normalized = String.downcase(String.trim(target)),
         true <- Protocol.validate_server_name(normalized),
         true <- allowed_delegated_port?(normalized) do
      {:ok, normalized}
    else
      _ -> :error
    end
  end

  defp allowed_delegated_port?(target) do
    case String.split(target, ":", parts: 2) do
      [_host] ->
        true

      [_host, port_str] ->
        case Integer.parse(port_str) do
          {port, ""} when port == 443 or (port >= 1024 and port <= 65_535) -> true
          {port, ""} when port > 0 and port <= 65_535 -> Config.allow_loopback?()
          _ -> false
        end
    end
  end

  defp do_request(method, logical_dest, target_authority, path_and_query, headers, body, opts) do
    case do_raw_http(method, target_authority, path_and_query, headers, body, opts) do
      {:ok, response} ->
        record_success(logical_dest)
        {:ok, response}

      {:error, reason} ->
        record_failure(logical_dest)
        {:error, reason}
    end
  end

  defp do_raw_http(method, target_authority, path_and_query, headers, body, opts) do
    case Application.get_env(:refmd, :federation_transport) do
      fun when is_function(fun, 5) ->
        fun.(method, target_authority, path_and_query, headers, body)

      {mod, fun} when is_atom(mod) and is_atom(fun) ->
        apply(mod, fun, [method, target_authority, path_and_query, headers, body])

      _ ->
        with_semaphore(fn ->
          scheme = choose_scheme(target_authority, opts)
          url = "#{scheme}://#{target_authority}#{path_and_query}"
          deadline_ms = Keyword.get(opts, :deadline_ms, 5_000)
          body_limit = Keyword.get(opts, :body_limit, 1_048_576)

          screen_opts =
            [
              allow_loopback: Config.allow_loopback?(),
              allowed_cidrs: Config.allowed_cidrs()
            ]
            |> maybe_put(:resolver, Keyword.get(opts, :resolver))

          with {:ok, screened} <- Attesto.OutboundTarget.screen(url, screen_opts) do
            Attesto.PinnedHTTP.request(screened,
              method: method,
              headers: headers,
              body: body,
              deadline: System.monotonic_time(:millisecond) + deadline_ms,
              connect_timeout: min(deadline_ms, 3_000),
              body_limit: body_limit,
              max_attempts: 2
            )
          end
        end)
    end
  end

  defp choose_scheme(authority, opts) do
    case Keyword.get(opts, :scheme) do
      scheme when scheme in ["http", "https"] ->
        scheme

      _ ->
        if Config.allow_loopback?() and loopback_authority?(authority), do: "http", else: "https"
    end
  end

  defp loopback_authority?(authority) do
    host = authority |> String.split(":", parts: 2) |> hd()
    host == "localhost" or String.ends_with?(host, ".localhost")
  end

  defp build_auth_header(origin, key_id, ts, nonce, sig) do
    nonce_b64 = Base.url_encode64(nonce, padding: false)
    sig_b64 = Base.url_encode64(sig, padding: false)

    ~s(Refmd-S2S origin="#{origin}",key_id="#{key_id}",ts="#{ts}",nonce="#{nonce_b64}",sig="#{sig_b64}")
  end

  ## Circuit breaker & concurrency semaphore

  defp circuit_open?(server) do
    ensure_tables()
    now_ms = Refmd.Clock.now_ms()

    case :ets.lookup(@circuit_table, server) do
      [{^server, _failures, open_until_ms}] when open_until_ms > now_ms -> true
      _ -> false
    end
  end

  defp record_success(server) do
    ensure_tables()
    :ets.delete(@circuit_table, server)
    :ok
  end

  defp record_failure(server) do
    ensure_tables()
    now_ms = Refmd.Clock.now_ms()

    failures =
      case :ets.lookup(@circuit_table, server) do
        [{^server, count, _}] -> count + 1
        _ -> 1
      end

    open_until =
      if failures >= @circuit_failure_threshold do
        backoff =
          min(300_000, 15_000 * Integer.pow(2, min(failures - @circuit_failure_threshold, 4)))

        now_ms + backoff
      else
        0
      end

    :ets.insert(@circuit_table, {server, failures, open_until})
    :ok
  end

  defp with_semaphore(fun) do
    ensure_tables()
    count = :ets.update_counter(@semaphore_table, :in_flight, {2, 1}, {:in_flight, 0})

    if count > @max_concurrent_requests do
      :ets.update_counter(@semaphore_table, :in_flight, {2, -1}, {:in_flight, 0})
      {:error, :concurrency_limited}
    else
      try do
        fun.()
      after
        :ets.update_counter(@semaphore_table, :in_flight, {2, -1}, {:in_flight, 0})
      end
    end
  end

  defp evict_well_known_if_full do
    if :ets.info(@well_known_table, :size) >= @max_well_known_entries do
      :ets.delete_all_objects(@well_known_table)
    end
  end

  defp maybe_put(kw, _key, nil), do: kw
  defp maybe_put(kw, key, val), do: Keyword.put(kw, key, val)

  defp ensure_tables do
    for table <- [@well_known_table, @circuit_table, @semaphore_table] do
      if :ets.whereis(table) == :undefined do
        try do
          :ets.new(table, [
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
end
