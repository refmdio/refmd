defmodule Refmd.Federation.Presence do
  @moduledoc """
  Ephemeral Cross-Server Presence EDU (Ephemeral Data Unit) relay (Phase 4).

  Relays opaque end-to-end encrypted/signed `PresenceMessage` / `PresenceMessageV2`
  frames across participating federated homeservers with:
  - **Zero database persistence** (never written to `objects` or `federation_outbox`).
  - **16 KiB raw payload cap** (matching `RefmdWeb.ResourceChannel`).
  - **Strict workspace peer ACL** (`Refmd.Federation.Sync.authorized_peer?/2`).
  - **Per-origin × workspace inbound rate limit** (20 msg/s) and
    **per-workspace outbound rate limit** (40 msg/s) + bounded outbound task
    concurrency semaphore (64 in-flight tasks) to prevent amplification or task DoS.
  - **Structural echo-loop prevention**: inbound S2S EDUs broadcast via
    `RefmdWeb.Endpoint.broadcast!/3` directly to joined `ResourceChannel` sockets
    (`handle_out`), which never invokes `ResourceChannel.handle_in/3` and thus
    never triggers outbound re-relay.
  """

  alias Refmd.Federation.{Config, HttpClient, State, Sync}
  alias RefmdWeb.ScopeStream

  @max_message 16 * 1024
  # Base64 encoding of 16 KiB is ceil(16384 / 3) * 4 = 21,848 bytes.
  @max_b64_message 21_848
  @inbound_per_second 20
  @outbound_per_second 40
  @max_outbound_inflight 64
  @peer_cache_ttl_ms 5_000
  @outbound_deadline_ms 2_000
  @semaphore_table :refmd_federation_semaphore

  @doc "Maximum raw presence EDU binary payload size in bytes (16 KiB)."
  def max_message, do: @max_message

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
    with {:ok, workspace} <- ScopeStream.decode_id(ws_b64),
         {:ok, resource} <- ScopeStream.decode_id(res_b64),
         {:ok, bytes} <- decode_message(msg_b64),
         true <- Sync.authorized_peer?(workspace, origin_server),
         :ok <- check_inbound_rate_limit(origin_server, workspace) do
      topic =
        "resource:" <>
          Base.url_encode64(workspace, padding: false) <>
          ":" <> Base.url_encode64(resource, padding: false)

      RefmdWeb.Endpoint.broadcast!(topic, "presence", {:binary, bytes})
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
  or `federation_outbox`, bounded by per-workspace rate limit and global outbound
  concurrency semaphore.
  """
  @spec relay_outbound(binary(), binary(), binary()) :: :ok
  def relay_outbound(<<_::128>> = workspace, <<_::128>> = resource, message)
      when is_binary(message) and byte_size(message) > 0 and byte_size(message) <= @max_message do
    if Config.enabled?() do
      peers = participating_peers(workspace)

      if peers != [] and allow_outbound?(workspace) do
        payload =
          Jason.encode!(%{
            "workspace" => Base.url_encode64(workspace, padding: false),
            "resource" => Base.url_encode64(resource, padding: false),
            "message" => Base.encode64(message)
          })

        Enum.each(peers, fn peer ->
          dispatch_presence(peer, payload)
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

  defp allow_outbound?(workspace) do
    key = "s2s_presence_out:" <> Base.encode16(workspace)
    match?({:allow, _}, Refmd.RateLimit.hit(key, 1_000, @outbound_per_second))
  end

  defp participating_peers(workspace) do
    now_ms = Refmd.Clock.now_ms()
    self_server = Config.server_name()

    peers =
      case State.get_cached_peers(workspace, now_ms) do
        {:ok, cached} ->
          cached

        :miss ->
          fresh = Sync.list_peers(workspace)
          State.put_cached_peers(workspace, fresh, @peer_cache_ttl_ms, now_ms)
          fresh
      end

    peers
    |> Enum.reject(&(&1 == self_server))
    |> Enum.filter(&Config.peer_allowed?/1)
  end

  defp dispatch_presence(peer, payload) do
    if acquire_outbound_slot() do
      case Task.Supervisor.start_child(Refmd.Federation.TaskSupervisor, fn ->
             try do
               _ =
                 HttpClient.signed_request(
                   :put,
                   peer,
                   "/_refmd/federation/v1/presence",
                   payload,
                   deadline_ms: @outbound_deadline_ms,
                   body_limit: 4_096
                 )
             after
               release_outbound_slot()
             end
           end) do
        {:ok, _pid} ->
          :ok

        _ ->
          release_outbound_slot()
          :ok
      end
    end

    :ok
  end

  defp acquire_outbound_slot do
    count =
      :ets.update_counter(@semaphore_table, :presence_outbound, {2, 1}, {:presence_outbound, 0})

    if count <= @max_outbound_inflight do
      true
    else
      release_outbound_slot()
      false
    end
  end

  defp release_outbound_slot do
    :ets.update_counter(
      @semaphore_table,
      :presence_outbound,
      {2, -1, 0, 0},
      {:presence_outbound, 0}
    )

    :ok
  end
end
