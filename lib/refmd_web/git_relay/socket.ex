defmodule RefmdWeb.GitRelay.Socket do
  @moduledoc """
  Zero-knowledge binary WebSocket-to-TCP tunnel for Git Smart HTTP (TLS 1.3)
  and Git-over-SSH (SSHv2).

  The socket never decrypts traffic and never logs payloads. It validates only:
  - For `:tls`: the first client bytes are a TLS ClientHello whose SNI matches
    the authorized target hostname.
  - For `:ssh`: both client and server open with an `SSH-2.0-` banner line.

  It enforces maximum connection duration, idle timeout, and total transferred
  bytes (64 MiB) before closing cleanly.
  """

  @behaviour WebSock

  alias Refmd.GitRelay.Policy
  alias RefmdWeb.GitRelay.Limits

  @connect_timeout_ms 10_000
  @max_duration_ms 60_000
  @idle_timeout_ms 30_000
  @max_total_bytes 64 * 1024 * 1024

  defstruct [
    :user_id,
    :host,
    :port,
    :proto,
    :ip,
    :tcp,
    :idle_ref,
    :client_verified,
    :server_verified,
    client_buf: <<>>,
    server_buf: <<>>,
    total_bytes: 0
  ]

  @impl true
  def init(%{user_id: user_id, host: host, port: port, proto: proto, ip: ip}) do
    case Limits.acquire(user_id, self()) do
      {:error, :too_many_connections} ->
        {:stop, :normal, {1008, "too many concurrent relay tunnels"}, %__MODULE__{}}

      :ok ->
        tcp_opts = [:binary, active: false, packet: :raw, nodelay: true]

        case :gen_tcp.connect(ip, port, tcp_opts, @connect_timeout_ms) do
          {:ok, tcp} ->
            Process.send_after(self(), :max_duration, @max_duration_ms)
            idle_ref = Process.send_after(self(), :idle_timeout, @idle_timeout_ms)

            # For SSH the server speaks its banner first, so enable active
            # reading immediately; for TLS wait until ClientHello+SNI passes.
            if proto == :ssh do
              :ok = :inet.setopts(tcp, active: :once)
            end

            state = %__MODULE__{
              user_id: user_id,
              host: host,
              port: port,
              proto: proto,
              ip: ip,
              tcp: tcp,
              idle_ref: idle_ref,
              client_verified: false,
              server_verified: proto == :tls
            }

            {:ok, state}

          {:error, _reason} ->
            {:stop, :normal, {1011, "upstream connection failed"}, %__MODULE__{}}
        end
    end
  end

  @impl true
  def handle_in({data, opcode: :binary}, state) do
    state = reset_idle(state)

    case charge_bytes(state, byte_size(data)) do
      {:error, state} ->
        {:stop, :normal, {1009, "transfer limit exceeded"}, state}

      {:ok, state} ->
        handle_client_bytes(data, state)
    end
  end

  def handle_in({_data, opcode: :text}, state) do
    {:stop, :normal, {1003, "binary frames only"}, state}
  end

  @impl true
  def handle_info({:tcp, tcp, data}, %{tcp: tcp} = state) do
    state = reset_idle(state)

    case charge_bytes(state, byte_size(data)) do
      {:error, state} ->
        {:stop, :normal, {1009, "transfer limit exceeded"}, state}

      {:ok, state} ->
        handle_server_bytes(data, state)
    end
  end

  def handle_info({:tcp_closed, tcp}, %{tcp: tcp} = state) do
    {:stop, :normal, {1000, "upstream closed"}, %{state | tcp: nil}}
  end

  def handle_info({:tcp_error, tcp, _reason}, %{tcp: tcp} = state) do
    {:stop, :normal, {1011, "upstream error"}, %{state | tcp: nil}}
  end

  def handle_info(:max_duration, state) do
    {:stop, :normal, {1000, "relay duration limit reached"}, state}
  end

  def handle_info(:idle_timeout, state) do
    {:stop, :normal, {1000, "relay idle timeout"}, state}
  end

  def handle_info(_other, state), do: {:ok, state}

  @impl true
  def terminate(_reason, %{tcp: tcp}) when is_port(tcp) do
    :gen_tcp.close(tcp)
    :ok
  end

  def terminate(_reason, _state), do: :ok

  defp handle_client_bytes(data, %{client_verified: true, tcp: tcp} = state) do
    case :gen_tcp.send(tcp, data) do
      :ok -> {:ok, state}
      {:error, _} -> {:stop, :normal, {1011, "upstream send failed"}, state}
    end
  end

  defp handle_client_bytes(data, %{proto: :tls, client_verified: false, tcp: tcp} = state) do
    buf = state.client_buf <> data

    case Policy.validate_tls_client_hello(buf, state.host) do
      :ok ->
        case :gen_tcp.send(tcp, buf) do
          :ok ->
            :ok = :inet.setopts(tcp, active: :once)
            {:ok, %{state | client_verified: true, client_buf: <<>>}}

          {:error, _} ->
            {:stop, :normal, {1011, "upstream send failed"}, state}
        end

      :more ->
        {:ok, %{state | client_buf: buf}}

      {:error, _reason} ->
        {:stop, :normal, {1008, "invalid TLS ClientHello or SNI mismatch"}, state}
    end
  end

  defp handle_client_bytes(data, %{proto: :ssh, client_verified: false, tcp: tcp} = state) do
    buf = state.client_buf <> data

    case Policy.validate_ssh_banner(buf) do
      :ok ->
        case :gen_tcp.send(tcp, buf) do
          :ok -> {:ok, %{state | client_verified: true, client_buf: <<>>}}
          {:error, _} -> {:stop, :normal, {1011, "upstream send failed"}, state}
        end

      :more ->
        {:ok, %{state | client_buf: buf}}

      {:error, _reason} ->
        {:stop, :normal, {1008, "invalid SSH client banner"}, state}
    end
  end

  defp handle_server_bytes(data, %{server_verified: true, tcp: tcp} = state) do
    :ok = :inet.setopts(tcp, active: :once)
    {:push, {:binary, data}, state}
  end

  defp handle_server_bytes(data, %{proto: :ssh, server_verified: false, tcp: tcp} = state) do
    buf = state.server_buf <> data

    case Policy.validate_ssh_banner(buf) do
      :ok ->
        :ok = :inet.setopts(tcp, active: :once)
        {:push, {:binary, buf}, %{state | server_verified: true, server_buf: <<>>}}

      :more ->
        :ok = :inet.setopts(tcp, active: :once)
        {:ok, %{state | server_buf: buf}}

      {:error, _reason} ->
        {:stop, :normal, {1008, "upstream is not an SSH-2.0 server"}, state}
    end
  end

  defp charge_bytes(state, n) do
    total = state.total_bytes + n

    if total > @max_total_bytes do
      {:error, state}
    else
      {:ok, %{state | total_bytes: total}}
    end
  end

  defp reset_idle(%{idle_ref: ref} = state) do
    if is_reference(ref), do: Process.cancel_timer(ref)
    %{state | idle_ref: Process.send_after(self(), :idle_timeout, @idle_timeout_ms)}
  end
end
