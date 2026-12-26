defmodule Refmd.NetPolicy do
  @moduledoc """
  Shared outbound network and SSRF screening policy for domain services
  (`Refmd.GitRelay.Policy`, `Refmd.Push`, `Refmd.Federation.HttpClient`).

  Screens IPv4, IPv6, IPv4-mapped IPv6 (`::ffff:0:0/96`), and NAT64
  (`64:ff9b::/96`) addresses against non-public ranges, resolves hostnames via
  DNS with all-record validation, and identifies local/loopback hostnames.
  """

  import Bitwise

  @doc "Returns `true` if `ip` is a public routable IP address."
  @spec public_ip?(:inet.ip_address()) :: boolean()
  def public_ip?(ip), do: allowed_ip?(ip, allow_loopback: false)

  @doc """
  Returns `true` if `ip` is permitted for outbound connections.

  Options:
  - `:allow_loopback` (default `false`) — permits `127.0.0.0/8` and `::1` for
    local development and tests.
  """
  @spec allowed_ip?(:inet.ip_address(), keyword()) :: boolean()
  def allowed_ip?(ip, opts \\ []) do
    do_allowed_ip?(ip, Keyword.get(opts, :allow_loopback, false))
  end

  @doc """
  Returns `true` if `host` is a local/internal hostname (`localhost`,
  `*.localhost`, `*.local`, `*.internal`).
  """
  @spec local_hostname?(String.t()) :: boolean()
  def local_hostname?(host) when is_binary(host) do
    normalized = host |> String.trim() |> String.downcase()

    loopback_hostname?(normalized) or
      normalized == "localhost." or
      String.ends_with?(normalized, ".local") or
      String.ends_with?(normalized, ".internal")
  end

  @doc "Returns `true` if `host` is `localhost` or `*.localhost`."
  @spec loopback_hostname?(String.t()) :: boolean()
  def loopback_hostname?(host) when is_binary(host) do
    normalized = host |> String.trim() |> String.downcase()
    normalized == "localhost" or String.ends_with?(normalized, ".localhost")
  end

  @doc """
  Returns `true` if `host` is not a blocked IP literal. Non-IP hostnames return
  `true`; IPv4 and bracketed/bare IPv6 literals are screened via `allowed_ip?/2`.
  """
  @spec allowed_host_literal?(String.t(), keyword()) :: boolean()
  def allowed_host_literal?(host, opts \\ []) when is_binary(host) do
    bare = host |> String.trim() |> String.trim_leading("[") |> String.trim_trailing("]")

    case :inet.parse_address(String.to_charlist(bare)) do
      {:ok, ip} -> allowed_ip?(ip, opts)
      {:error, _} -> true
    end
  end

  @doc """
  Resolves `host` via DNS (both A and AAAA records) and verifies every returned
  IP passes `allowed_ip?/2`. Returns `{:ok, ip}` so callers can connect
  directly to the validated IP without a second DNS lookup (preventing DNS
  rebinding).
  """
  @spec resolve_and_validate(String.t(), keyword()) ::
          {:ok, :inet.ip_address()} | {:error, :dns_failed | :blocked_ip}
  def resolve_and_validate(host, opts \\ []) when is_binary(host) do
    char_host = String.to_charlist(host)

    ips =
      case :inet.parse_address(char_host) do
        {:ok, ip} ->
          [ip]

        {:error, _} ->
          v4 =
            case :inet.getaddrs(char_host, :inet) do
              {:ok, addrs} -> addrs
              {:error, _} -> []
            end

          v6 =
            case :inet.getaddrs(char_host, :inet6) do
              {:ok, addrs} -> addrs
              {:error, _} -> []
            end

          v4 ++ v6
      end

    case ips do
      [] ->
        {:error, :dns_failed}

      addrs ->
        if Enum.all?(addrs, &allowed_ip?(&1, opts)) do
          {:ok, hd(addrs)}
        else
          {:error, :blocked_ip}
        end
    end
  end

  defp do_allowed_ip?({127, _, _, _}, true), do: true
  defp do_allowed_ip?({0, 0, 0, 0, 0, 0, 0, 1}, true), do: true

  defp do_allowed_ip?({a, b, c, d}, _allow_loopback) do
    cond do
      # 0.0.0.0/8 (this network)
      a == 0 -> false
      # 10.0.0.0/8 (RFC 1918)
      a == 10 -> false
      # 100.64.0.0/10 (CGNAT, RFC 6598)
      a == 100 and b >= 64 and b <= 127 -> false
      # 127.0.0.0/8 (loopback)
      a == 127 -> false
      # 169.254.0.0/16 (link-local / cloud metadata)
      a == 169 and b == 254 -> false
      # 172.16.0.0/12 (RFC 1918)
      a == 172 and b >= 16 and b <= 31 -> false
      # 192.0.0.0/24 (IETF protocol assignments)
      a == 192 and b == 0 and c == 0 -> false
      # 192.0.2.0/24 (TEST-NET-1)
      a == 192 and b == 0 and c == 2 -> false
      # 192.168.0.0/16 (RFC 1918)
      a == 192 and b == 168 -> false
      # 198.18.0.0/15 (benchmarking)
      a == 198 and b in [18, 19] -> false
      # 198.51.100.0/24 (TEST-NET-2)
      a == 198 and b == 51 and c == 100 -> false
      # 203.0.113.0/24 (TEST-NET-3)
      a == 203 and b == 0 and c == 113 -> false
      # 224.0.0.0/4 (multicast) and 240.0.0.0/4 (reserved/broadcast)
      a >= 224 -> false
      # 255.255.255.255 covered above
      is_integer(d) -> true
    end
  end

  # IPv4-mapped IPv6 ::ffff:a.b.c.d
  defp do_allowed_ip?({0, 0, 0, 0, 0, 0xFFFF, hi, lo}, allow_loopback) do
    do_allowed_ip?({hi >>> 8, hi &&& 0xFF, lo >>> 8, lo &&& 0xFF}, allow_loopback)
  end

  # NAT64 well-known prefix 64:ff9b::/96
  defp do_allowed_ip?({0x0064, 0xFF9B, 0, 0, 0, 0, hi, lo}, allow_loopback) do
    do_allowed_ip?({hi >>> 8, hi &&& 0xFF, lo >>> 8, lo &&& 0xFF}, allow_loopback)
  end

  defp do_allowed_ip?({s1, s2, s3, s4, s5, s6, s7, s8}, _allow_loopback) do
    cond do
      # :: (unspecified) and ::1 (loopback)
      {s1, s2, s3, s4, s5, s6, s7} == {0, 0, 0, 0, 0, 0, 0} and s8 in [0, 1] -> false
      # fc00::/7 (Unique Local Address)
      (s1 &&& 0xFE00) == 0xFC00 -> false
      # fe80::/10 (Link-Local)
      (s1 &&& 0xFFC0) == 0xFE80 -> false
      # ff00::/8 (Multicast)
      (s1 &&& 0xFF00) == 0xFF00 -> false
      # 2001:db8::/32 (Documentation)
      s1 == 0x2001 and s2 == 0x0DB8 -> false
      # 100::/64 (Discard-Only)
      s1 == 0x0100 and s2 == 0 and s3 == 0 and s4 == 0 -> false
      true -> true
    end
  end
end
