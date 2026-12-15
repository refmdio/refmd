defmodule RefmdWeb.Plugs.TrustedProxy do
  @moduledoc """
  Single trust gate for reverse-proxy forwarding headers (`x-forwarded-proto`,
  `x-forwarded-for`).

  Only requests whose real TCP socket peer (`Plug.Conn.get_peer_data/1`,
  unmapped from IPv4-mapped IPv6 via `Attesto.IPAddress.unmap_ipv4/1`) falls
  within the configured `REFMD_TRUSTED_PROXIES` CIDR allowlist have their
  `conn.scheme`, `conn.port`, and `conn.remote_ip` rewritten.

  Connections from untrusted peers ignore all `x-forwarded-*` headers
  (fail-closed). `x-forwarded-host` is never trusted automatically.
  """

  @behaviour Plug

  import Plug.Conn

  @loopback_cidrs ["127.0.0.0/8", "::1/128"]
  @private_cidrs [
    "127.0.0.0/8",
    "::1/128",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "100.64.0.0/10",
    "fc00::/7"
  ]

  @private_parsed Attesto.IPAddress.parse_cidrs!(@private_cidrs)

  @doc "CIDR strings representing loopback addresses."
  @spec loopback_cidrs() :: [String.t()]
  def loopback_cidrs, do: @loopback_cidrs

  @doc "CIDR strings representing loopback and RFC 1918 / RFC 6598 / RFC 4193 private networks."
  @spec private_cidrs() :: [String.t()]
  def private_cidrs, do: @private_cidrs

  @doc """
  Parses a comma-separated `REFMD_TRUSTED_PROXIES` string into normalized CIDR
  strings suitable for both `RefmdWeb.Plugs.TrustedProxy` and
  `AttestoPhoenix.Config`.

  Supports `"loopback"` and `"private"` presets, bare IPv4/IPv6 addresses
  (converted to `/32` or `/128`), and CIDR blocks.
  """
  @spec parse_env(String.t() | nil) :: [String.t()]
  def parse_env(nil), do: []

  def parse_env(raw) when is_binary(raw) do
    raw
    |> String.split(",", trim: true)
    |> Enum.map(&String.trim/1)
    |> Enum.reject(&(&1 == ""))
    |> Enum.flat_map(&expand_entry/1)
    |> Enum.uniq()
  end

  @doc "Returns true when the real socket peer address is loopback or private."
  @spec private_peer?(Plug.Conn.t()) :: boolean()
  def private_peer?(%Plug.Conn{} = conn) do
    case socket_peer_ip(conn) do
      ip when is_tuple(ip) -> Attesto.IPAddress.in_any_cidr?(ip, @private_parsed)
      _ -> false
    end
  end

  @doc "Returns true when the real socket peer address matches the configured trusted proxies."
  @spec trusted_peer?(Plug.Conn.t()) :: boolean()
  def trusted_peer?(%Plug.Conn{} = conn) do
    case {socket_peer_ip(conn), parsed_trusted_cidrs()} do
      {ip, [_ | _] = cidrs} when is_tuple(ip) ->
        Attesto.IPAddress.in_any_cidr?(ip, cidrs)

      _ ->
        false
    end
  end

  @impl true
  def init(opts), do: opts

  @impl true
  def call(%Plug.Conn{} = conn, _opts) do
    cidrs = parsed_trusted_cidrs()

    case {socket_peer_ip(conn), cidrs} do
      {ip, [_ | _]} when is_tuple(ip) ->
        if Attesto.IPAddress.in_any_cidr?(ip, cidrs) do
          conn
          |> put_private(:refmd_trusted_proxy, true)
          |> rewrite_scheme()
          |> rewrite_remote_ip(cidrs)
        else
          conn
        end

      _ ->
        conn
    end
  end

  defp rewrite_scheme(conn) do
    case rightmost_token(conn, "x-forwarded-proto") do
      "https" -> %{conn | scheme: :https, port: 443}
      "http" -> %{conn | scheme: :http, port: 80}
      _ -> conn
    end
  end

  # Walk the X-Forwarded-For chain from right (most recently appended by the
  # trusted proxy) to left, skipping trusted proxy hops so client-injected
  # leftmost values cannot spoof the client IP.
  defp rewrite_remote_ip(conn, trusted_cidrs) do
    hops =
      conn
      |> get_req_header("x-forwarded-for")
      |> Enum.flat_map(&String.split(&1, ","))
      |> Enum.map(&String.trim/1)
      |> Enum.reject(&(&1 == ""))
      |> Enum.reverse()

    case pick_client_ip(hops, trusted_cidrs) do
      nil -> conn
      client_ip -> %{conn | remote_ip: client_ip}
    end
  end

  defp pick_client_ip([], _trusted_cidrs), do: nil

  defp pick_client_ip(reversed_hops, trusted_cidrs) do
    parsed =
      Enum.reduce_while(reversed_hops, [], fn raw, acc ->
        case parse_ip(raw) do
          {:ok, ip} -> {:cont, [ip | acc]}
          :error -> {:halt, :invalid}
        end
      end)

    case parsed do
      :invalid ->
        nil

      [] ->
        nil

      ips ->
        # `ips` is back in left-to-right order; inspect right-to-left for the
        # first hop that is not itself a trusted proxy.
        ips
        |> Enum.reverse()
        |> Enum.find(fn ip -> not Attesto.IPAddress.in_any_cidr?(ip, trusted_cidrs) end)
        |> case do
          nil -> List.first(ips)
          client_ip -> client_ip
        end
    end
  end

  defp rightmost_token(conn, header) do
    conn
    |> get_req_header(header)
    |> Enum.flat_map(&String.split(&1, ","))
    |> List.last()
    |> case do
      value when is_binary(value) -> value |> String.trim() |> String.downcase()
      _ -> nil
    end
  end

  defp socket_peer_ip(conn) do
    case Plug.Conn.get_peer_data(conn) do
      %{address: address} when is_tuple(address) -> Attesto.IPAddress.unmap_ipv4(address)
      _ -> nil
    end
  rescue
    _ -> nil
  end

  defp parsed_trusted_cidrs do
    case Application.get_env(:refmd, :trusted_proxies, []) do
      [] ->
        []

      cidrs when is_list(cidrs) ->
        normalized = Enum.flat_map(cidrs, &expand_entry/1)
        Attesto.IPAddress.parse_cidrs!(normalized)
    end
  end

  defp expand_entry(entry) when is_binary(entry) do
    case String.downcase(entry) do
      "loopback" ->
        @loopback_cidrs

      "private" ->
        @private_cidrs

      _ ->
        if String.contains?(entry, "/") do
          [entry]
        else
          case parse_ip(entry) do
            {:ok, {_a, _b, _c, _d} = ipv4} ->
              ["#{:inet.ntoa(ipv4)}/32"]

            {:ok, ipv6} ->
              ["#{:inet.ntoa(ipv6)}/128"]

            :error ->
              raise ArgumentError, "invalid trusted proxy entry #{inspect(entry)}"
          end
        end
    end
  end

  defp parse_ip(raw) when is_binary(raw) do
    cleaned = raw |> String.trim() |> String.trim_leading("[") |> String.trim_trailing("]")

    case :inet.parse_strict_address(String.to_charlist(cleaned)) do
      {:ok, ip} -> {:ok, Attesto.IPAddress.unmap_ipv4(ip)}
      {:error, _} -> :error
    end
  end
end
