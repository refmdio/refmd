defmodule Refmd.Federation.HttpTransport do
  @moduledoc """
  SSRF-hardened outbound HTTP transport, `.well-known/refmd/server` delegation
  resolver, concurrency semaphore, and per-domain circuit breaker for S2S
  federation.

  Kept free of `Refmd.Federation.ServerKeyStore` dependencies so remote key
  fetching (`ServerKeyStore.Remote`) and signed S2S calls (`HttpClient`) share
  the same hardened transport without forming a dependency cycle.
  """

  alias Refmd.Federation.{Config, State}
  alias Refmd.{NetPolicy, Protocol}

  @well_known_table :refmd_federation_well_known
  @circuit_table :refmd_federation_circuits
  @semaphore_table :refmd_federation_semaphore

  @max_well_known_entries 2_048
  @max_circuit_entries 4_096
  @well_known_positive_ttl_ms 60 * 60 * 1000
  @well_known_negative_ttl_ms 5 * 60 * 1000
  @well_known_min_reresolve_ms 5 * 60 * 1000
  @circuit_failure_threshold 5
  @max_concurrent_requests 32

  @doc "Performs an unsigned GET request (used for `.well-known` and `/_refmd/key/v1/server`)."
  @spec unsigned_get(String.t(), String.t(), keyword()) ::
          {:ok, %{status: non_neg_integer(), headers: list(), body: binary()}} | {:error, term()}
  def unsigned_get(server_name, path_and_query, opts \\ []) do
    with :ok <- check_destination(server_name),
         {:ok, target_authority} <- resolve_server_target(server_name, opts) do
      request(:get, server_name, target_authority, path_and_query, [], nil, opts)
    end
  end

  @doc "Checks destination allowlist/circuit-breaker and resolves `.well-known` authority."
  @spec prepare_destination(String.t(), keyword()) :: {:ok, String.t()} | {:error, term()}
  def prepare_destination(dest, opts \\ []) do
    with :ok <- check_destination(dest) do
      resolve_server_target(dest, opts)
    end
  end

  @doc "Executes an HTTP request to `target_authority` while updating `logical_dest`'s circuit breaker."
  @spec request(
          atom(),
          String.t(),
          String.t(),
          String.t(),
          list(),
          binary() | nil,
          keyword()
        ) ::
          {:ok, %{status: non_neg_integer(), headers: list(), body: binary()}} | {:error, term()}
  def request(method, logical_dest, target_authority, path_and_query, headers, body, opts) do
    case do_raw_http(method, target_authority, path_and_query, headers, body, opts) do
      {:ok, response} ->
        record_success(logical_dest)
        {:ok, response}

      {:error, :concurrency_limited} ->
        # Local backpressure is never a remote peer fault and must not trip circuit breakers.
        {:error, :concurrency_limited}

      {:error, reason} ->
        record_failure(logical_dest)
        {:error, reason}
    end
  end

  @doc "Resolves `server_name` through at most 1 `.well-known/refmd/server` hop."
  @spec resolve_server_target(String.t(), keyword()) :: {:ok, String.t()} | {:error, term()}
  def resolve_server_target(server_name, opts \\ []) when is_binary(server_name) do
    server = String.downcase(String.trim(server_name))

    if not Protocol.validate_server_name(server) do
      {:error, :invalid_server_name}
    else
      if String.contains?(server, ":") do
        {:ok, server}
      else
        now_ms = Refmd.Clock.now_ms()

        case :ets.lookup(@well_known_table, server) do
          [{^server, {:ok, delegated}, _fetched_ms, expires_ms}] when expires_ms > now_ms ->
            {:ok, delegated}

          [{^server, :none, _fetched_ms, expires_ms}] when expires_ms > now_ms ->
            {:ok, server}

          _ ->
            fetch_well_known(server, now_ms, opts)
        end
      end
    end
  end

  @doc "Clears in-memory `.well-known` and circuit-breaker ETS caches (used in tests)."
  def clear_caches do
    State.clear_all()
  end

  defp check_destination(server) do
    cond do
      not Config.enabled?() -> {:error, :federation_disabled}
      not Config.peer_allowed?(server) -> {:error, :peer_not_allowed}
      circuit_open?(server) -> {:error, :circuit_open}
      true -> :ok
    end
  end

  defp fetch_well_known(server, now_ms, opts) do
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

    evict_if_full(@well_known_table, @max_well_known_entries)

    case result do
      {:ok, %{status: 200, body: body}} ->
        case parse_well_known(body) do
          {:ok, delegated} ->
            :ets.insert(
              @well_known_table,
              {server, {:ok, delegated}, now_ms, now_ms + @well_known_positive_ttl_ms}
            )

            {:ok, delegated}

          :error ->
            :ets.insert(
              @well_known_table,
              {server, :none, now_ms, now_ms + @well_known_negative_ttl_ms}
            )

            {:ok, server}
        end

      _ ->
        :ets.insert(
          @well_known_table,
          {server, :none, now_ms, now_ms + @well_known_negative_ttl_ms}
        )

        {:ok, server}
    end
  end

  defp parse_well_known(body) when is_binary(body) do
    with {:ok, %{"server" => target}} when is_binary(target) <- JSON.decode(body),
         normalized = String.downcase(String.trim(target)),
         true <- Protocol.validate_server_name(normalized),
         true <- allowed_delegated_port?(normalized),
         true <- delegated_target_permitted?(normalized) do
      {:ok, normalized}
    else
      _ -> :error
    end
  end

  defp delegated_target_permitted?(target) do
    host = target |> String.split(":", parts: 2) |> hd()
    self_server = Config.server_name()
    self_host = self_server |> String.split(":", parts: 2) |> hd()
    denylist = Config.denylist()

    target != self_server and host != self_host and target not in denylist and
      host not in denylist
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

  defp do_raw_http(method, target_authority, path_and_query, headers, body, opts) do
    case Application.get_env(:refmd, :federation_transport) do
      fun when is_function(fun, 5) ->
        fun.(method, target_authority, path_and_query, headers, body)

      {mod, fun} when is_atom(mod) and is_atom(fun) ->
        apply(mod, fun, [method, target_authority, path_and_query, headers, body])

      _ ->
        {sem_key, sem_max} = Keyword.get(opts, :semaphore, {:in_flight, @max_concurrent_requests})

        with_semaphore(sem_key, sem_max, fn ->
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
    authority
    |> String.split(":", parts: 2)
    |> hd()
    |> NetPolicy.loopback_hostname?()
  end

  defp circuit_open?(server) do
    now_ms = Refmd.Clock.now_ms()

    case :ets.lookup(@circuit_table, server) do
      [{^server, _failures, open_until_ms}] when open_until_ms > now_ms -> true
      _ -> false
    end
  end

  defp record_success(server) do
    :ets.delete(@circuit_table, server)
    :ok
  end

  defp record_failure(server) do
    now_ms = Refmd.Clock.now_ms()
    evict_if_full(@circuit_table, @max_circuit_entries)

    failures =
      case :ets.lookup(@circuit_table, server) do
        [{^server, count, _}] -> count + 1
        _ -> 1
      end

    if failures >= 2 do
      case :ets.lookup(@well_known_table, server) do
        [{^server, _val, fetched_ms, _exp}]
        when now_ms - fetched_ms >= @well_known_min_reresolve_ms ->
          :ets.delete(@well_known_table, server)

        _ ->
          :ok
      end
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

  defp with_semaphore(sem_key, max_concurrent, fun) do
    count = :ets.update_counter(@semaphore_table, sem_key, {2, 1}, {sem_key, 0})

    if count > max_concurrent do
      :ets.update_counter(@semaphore_table, sem_key, {2, -1, 0, 0}, {sem_key, 0})
      {:error, :concurrency_limited}
    else
      try do
        fun.()
      after
        :ets.update_counter(@semaphore_table, sem_key, {2, -1, 0, 0}, {sem_key, 0})
      end
    end
  end

  defp evict_if_full(table, limit) do
    if :ets.info(table, :size) >= limit do
      table
      |> :ets.tab2list()
      |> Enum.take(div(limit, 4))
      |> Enum.each(fn tuple -> :ets.delete(table, elem(tuple, 0)) end)
    end
  end

  defp maybe_put(kw, _key, nil), do: kw
  defp maybe_put(kw, key, val), do: Keyword.put(kw, key, val)
end
