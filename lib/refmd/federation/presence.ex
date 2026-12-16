defmodule Refmd.Federation.Presence do
  @moduledoc """
  Ephemeral Cross-Server Presence EDU (Ephemeral Data Unit) relay.

  Relays opaque end-to-end encrypted/signed `PresenceMessage` / `PresenceMessageV2`
  frames across participating federated homeservers with:
  - **Zero database persistence** (never written to `objects`, `federation_outbox`,
    or `federation_s2s_nonces`).
  - **16 KiB raw payload cap** (matching `RefmdWeb.ResourceChannel`).
  - **Strict workspace peer ACL** backed by a cluster-invalidated, TOCTOU-free
    ETS peer cache that fast-rejects unknown workspaces without spawning
    `ScopeServer` processes or contending on workspace write locks.
  - **Aligned rate limits & isolated concurrency**:
    - Inbound: 20 msg/s per `origin × workspace` (checked before ACL/DB).
    - Outbound: 20 msg/s per `workspace`, 30 msg/s per `peer`, dedicated
      `HttpClient` semaphore `{:presence_http, 16}` (isolated from durable sync
      and control-plane traffic), and max 3 concurrent in-flight tasks per peer.
  - **Structural echo-loop prevention**: inbound S2S EDUs broadcast via
    `Phoenix.PubSub` (`{:federated_presence, bytes}`) to joined
    `ResourceChannel` processes, which push directly to clients (`handle_info`)
    and never invoke `handle_in/3` or trigger outbound re-relay.
  """

  alias Refmd.Federation.{Config, HttpClient, State, Sync}
  alias Refmd.Sync.Codec

  @max_message 16 * 1024
  # Base64 encoding of 16 KiB is ceil(16384 / 3) * 4 = 21,848 bytes.
  @max_b64_message 21_848
  @inbound_per_second 20
  @outbound_per_second 20
  @outbound_peer_per_second 30
  @max_outbound_inflight 16
  @max_peer_inflight 3
  @peer_cache_ttl_ms 5_000
  @outbound_deadline_ms 2_000
  @semaphore_table :refmd_federation_semaphore

  @doc "PubSub topic for federated presence frames of a workspace resource."
  @spec topic(binary(), binary()) :: String.t()
  def topic(<<_::128>> = workspace, <<_::128>> = resource) do
    "federation:presence:" <>
      Base.url_encode64(workspace, padding: false) <>
      ":" <> Base.url_encode64(resource, padding: false)
  end

  @doc """
  Validates and relays an inbound S2S presence EDU (`PUT /_refmd/federation/v1/presence`)
  to local `ResourceChannel` subscribers for the workspace resource.

  Performs zero database writes.
  """
  @spec receive_presence(String.t(), map()) ::
          :ok | {:error, :forbidden | :too_large | :rate_limited | :invalid}
  def receive_presence(origin_server, %{
        "workspace" => ws_b64,
        "resource" => res_b64,
        "message" => msg_b64
      })
      when is_binary(origin_server) and is_binary(ws_b64) and is_binary(res_b64) and
             is_binary(msg_b64) do
    origin = String.downcase(String.trim(origin_server))

    with {:ok, workspace} <- Codec.decode_id(ws_b64),
         {:ok, resource} <- Codec.decode_id(res_b64),
         {:ok, bytes} <- decode_message(msg_b64),
         :ok <- check_inbound_rate_limit(origin, workspace),
         true <- authorized_presence_peer?(workspace, origin) do
      Phoenix.PubSub.broadcast!(
        Refmd.PubSub,
        topic(workspace, resource),
        {:federated_presence, bytes}
      )

      :ok
    else
      false -> {:error, :forbidden}
      {:error, reason} -> {:error, reason}
      _ -> {:error, :invalid}
    end
  end

  def receive_presence(_origin, _params), do: {:error, :invalid}

  @doc """
  Best-effort asynchronous fan-out of a local `ResourceChannel` presence message
  to participating remote homeservers via `PUT /_refmd/federation/v1/presence`.

  Fire-and-forget under `Refmd.Federation.TaskSupervisor`: never persisted to DB
  or `federation_outbox`, uses an isolated HTTP semaphore so slow peers can never
  starve durable sync, and rescues transient DB errors so local presence channels
  are never disrupted.
  """
  @spec relay_outbound(binary(), binary(), binary()) :: :ok
  def relay_outbound(<<_::128>> = workspace, <<_::128>> = resource, message)
      when is_binary(message) and byte_size(message) > 0 and byte_size(message) <= @max_message do
    if Config.enabled?() do
      peers = safe_active_peers(workspace)

      if peers != [] and allow_outbound_workspace?(workspace) do
        payload =
          Jason.encode!(%{
            "workspace" => Base.url_encode64(workspace, padding: false),
            "resource" => Base.url_encode64(resource, padding: false),
            "message" => Base.encode64(message)
          })

        Enum.each(peers, fn peer ->
          if allow_outbound_peer?(peer) do
            dispatch_presence(peer, payload)
          end
        end)
      end
    end

    :ok
  end

  def relay_outbound(_workspace, _resource, _message), do: :ok

  defp decode_message(msg_b64) do
    cond do
      byte_size(msg_b64) == 0 ->
        {:error, :invalid}

      byte_size(msg_b64) > @max_b64_message ->
        {:error, :too_large}

      true ->
        case Base.decode64(msg_b64) do
          {:ok, <<>>} -> {:error, :invalid}
          {:ok, bytes} when byte_size(bytes) > @max_message -> {:error, :too_large}
          {:ok, bytes} -> {:ok, bytes}
          :error -> {:error, :invalid}
        end
    end
  end

  defp check_inbound_rate_limit(origin, workspace) do
    key = "s2s_presence:#{origin}:" <> Base.encode16(workspace)

    case Refmd.RateLimit.hit(key, 1_000, @inbound_per_second) do
      {:allow, _} -> :ok
      {:deny, _} -> {:error, :rate_limited}
    end
  end

  defp allow_outbound_workspace?(workspace) do
    key = "s2s_presence_out:" <> Base.encode16(workspace)
    match?({:allow, _}, Refmd.RateLimit.hit(key, 1_000, @outbound_per_second))
  end

  defp allow_outbound_peer?(peer) do
    key = "s2s_presence_out_peer:" <> peer
    match?({:allow, _}, Refmd.RateLimit.hit(key, 1_000, @outbound_peer_per_second))
  end

  defp authorized_presence_peer?(workspace, origin) do
    origin in active_peers(workspace)
  end

  # Never let a transient DB timeout on cache miss tear down a local ResourceChannel.
  defp safe_active_peers(workspace) do
    active_peers(workspace)
  rescue
    _ -> []
  catch
    :exit, _ -> []
  end

  # Returns the verified active remote peers of `workspace` (excluding deleted
  # workspaces and peers with zero active members), cached in bounded ETS with
  # cluster-wide PubSub invalidation and monotonic generation TOCTOU protection.
  # Unknown workspaces with no rows in `workspace_federation_peers` return `[]`
  # immediately without spawning `ScopeServer` or polluting the cache.
  defp active_peers(workspace) do
    now_ms = Refmd.Clock.now_ms()
    self_server = Config.server_name()

    peers =
      case State.get_cached_peers(workspace, now_ms) do
        {:ok, cached} ->
          cached

        :miss ->
          gen = State.peer_cache_gen(workspace)
          raw_peers = Sync.list_peers(workspace)

          if raw_peers == [] do
            []
          else
            verified = Enum.filter(raw_peers, &Sync.authorized_peer?(workspace, &1))
            State.put_cached_peers(workspace, verified, @peer_cache_ttl_ms, now_ms, gen)
            verified
          end
      end

    peers
    |> Enum.reject(&(&1 == self_server))
    |> Enum.filter(&Config.peer_allowed?/1)
  end

  defp dispatch_presence(peer, payload) do
    if acquire_slots(peer) do
      case Task.Supervisor.start_child(Refmd.Federation.TaskSupervisor, fn ->
             try do
               _ =
                 HttpClient.signed_request(
                   :put,
                   peer,
                   "/_refmd/federation/v1/presence",
                   payload,
                   deadline_ms: @outbound_deadline_ms,
                   body_limit: 4_096,
                   semaphore: {:presence_http, @max_outbound_inflight}
                 )
             after
               release_slots(peer)
             end
           end) do
        {:ok, _pid} ->
          :ok

        _ ->
          release_slots(peer)
          :ok
      end
    end

    :ok
  end

  defp acquire_slots(peer) do
    global =
      :ets.update_counter(@semaphore_table, :presence_outbound, {2, 1}, {:presence_outbound, 0})

    if global <= @max_outbound_inflight do
      peer_key = {:presence_peer, peer}
      per_peer = :ets.update_counter(@semaphore_table, peer_key, {2, 1}, {peer_key, 0})

      if per_peer <= @max_peer_inflight do
        true
      else
        :ets.update_counter(@semaphore_table, peer_key, {2, -1, 0, 0}, {peer_key, 0})

        :ets.update_counter(
          @semaphore_table,
          :presence_outbound,
          {2, -1, 0, 0},
          {:presence_outbound, 0}
        )

        false
      end
    else
      :ets.update_counter(
        @semaphore_table,
        :presence_outbound,
        {2, -1, 0, 0},
        {:presence_outbound, 0}
      )

      false
    end
  end

  defp release_slots(peer) do
    peer_key = {:presence_peer, peer}
    :ets.update_counter(@semaphore_table, peer_key, {2, -1, 0, 0}, {peer_key, 0})

    :ets.update_counter(
      @semaphore_table,
      :presence_outbound,
      {2, -1, 0, 0},
      {:presence_outbound, 0}
    )

    :ok
  end
end
