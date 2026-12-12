defmodule RefmdWeb.GitRelay.Policy do
  @moduledoc """
  Validation, SSRF defense, and zero-decryption protocol framing checks for
  the zero-knowledge Git tunnel relay.

  The relay never terminates TLS or SSH; it inspects only the unencrypted
  initial handshake framing (TLS ClientHello + SNI, or SSH-2.0 banner) and
  connects directly to a DNS-resolved, SSRF-checked public IP address.
  """

  import Bitwise

  @default_ports [443, 22]
  @max_client_hello 16_384
  @max_ssh_banner 255

  @type proto :: :tls | :ssh
  @type target :: %{host: String.t(), port: pos_integer(), proto: proto()}

  @doc "Whether the built-in Git relay is enabled."
  @spec enabled?() :: boolean()
  def enabled? do
    cfg()[:enabled] != false
  end

  @doc "Optional external relay WebSocket URL, or `nil` to use this server."
  @spec external_url() :: String.t() | nil
  def external_url do
    case cfg()[:url] do
      url when is_binary(url) and url != "" -> url
      _ -> nil
    end
  end

  @doc "Allowed destination TCP ports."
  @spec allowed_ports() :: [pos_integer()]
  def allowed_ports do
    case cfg()[:allowed_ports] do
      ports when is_list(ports) and ports != [] -> ports
      _ -> @default_ports
    end
  end

  @doc "Allowed destination hosts (`:any` or a list of lowercase hostnames / `.suffix` rules)."
  @spec allowed_hosts() :: :any | [String.t()]
  def allowed_hosts do
    case cfg()[:allowed_hosts] do
      hosts when is_list(hosts) and hosts != [] -> hosts
      _ -> :any
    end
  end

  @doc "Whether loopback targets are allowed (intended for local integration tests only)."
  @spec allow_loopback?() :: boolean()
  def allow_loopback? do
    cfg()[:allow_loopback] == true
  end

  @doc "Validates `{host, port, proto}` requested for a relay tunnel."
  @spec validate_target(term(), term(), term()) :: {:ok, target()} | {:error, atom()}
  def validate_target(host, port, proto) do
    with {:ok, proto_atom} <- parse_proto(proto),
         {:ok, port_int} <- parse_port(port, proto_atom),
         {:ok, norm_host} <- normalize_host(host),
         :ok <- check_port_allowed(port_int),
         :ok <- check_host_allowed(norm_host) do
      {:ok, %{host: norm_host, port: port_int, proto: proto_atom}}
    end
  end

  @doc """
  Resolves `host` via DNS and verifies every returned IP is public (or loopback
  when `allow_loopback: true` is configured for tests). Returns the validated
  IP tuple so the caller connects directly without a second DNS lookup
  (preventing DNS rebinding).
  """
  @spec resolve_and_validate(String.t(), keyword()) ::
          {:ok, :inet.ip_address()} | {:error, atom()}
  def resolve_and_validate(host, opts \\ []) when is_binary(host) do
    allow_loopback = Keyword.get(opts, :allow_loopback, allow_loopback?())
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
        if Enum.all?(addrs, &allowed_ip?(&1, allow_loopback)) do
          {:ok, hd(addrs)}
        else
          {:error, :blocked_ip}
        end
    end
  end

  @doc "Returns `true` if `ip` is a public routable IP address."
  @spec public_ip?(:inet.ip_address()) :: boolean()
  def public_ip?(ip), do: allowed_ip?(ip, false)

  @doc false
  @spec allowed_ip?(:inet.ip_address(), boolean()) :: boolean()
  def allowed_ip?({127, _, _, _}, true), do: true
  def allowed_ip?({0, 0, 0, 0, 0, 0, 0, 1}, true), do: true

  def allowed_ip?({a, b, c, d}, _allow_loopback) do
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
  def allowed_ip?({0, 0, 0, 0, 0, 0xFFFF, hi, lo}, allow_loopback) do
    allowed_ip?({hi >>> 8, hi &&& 0xFF, lo >>> 8, lo &&& 0xFF}, allow_loopback)
  end

  # NAT64 well-known prefix 64:ff9b::/96
  def allowed_ip?({0x0064, 0xFF9B, 0, 0, 0, 0, hi, lo}, allow_loopback) do
    allowed_ip?({hi >>> 8, hi &&& 0xFF, lo >>> 8, lo &&& 0xFF}, allow_loopback)
  end

  def allowed_ip?({s1, s2, s3, s4, s5, s6, s7, s8}, _allow_loopback) do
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

  @doc """
  Verifies without decryption that `bytes` starts with a TLS ClientHello
  record whose SNI extension matches `expected_host`.

  Returns `:ok`, `:more` (wait for more bytes of the first record), or
  `{:error, reason}`.
  """
  @spec validate_tls_client_hello(binary(), String.t()) :: :ok | :more | {:error, atom()}
  def validate_tls_client_hello(bytes, expected_host)
      when is_binary(bytes) and is_binary(expected_host) do
    cond do
      byte_size(bytes) > @max_client_hello + 5 ->
        {:error, :invalid_tls_hello}

      byte_size(bytes) < 5 ->
        :more

      true ->
        <<content_type::8, major::8, minor::8, record_len::16, rest::binary>> = bytes

        cond do
          content_type != 22 or major != 3 or minor > 4 ->
            {:error, :not_tls_client_hello}

          record_len == 0 or record_len > @max_client_hello ->
            {:error, :invalid_tls_hello}

          byte_size(rest) < record_len ->
            :more

          true ->
            <<record::binary-size(^record_len), _::binary>> = rest
            parse_client_hello_sni(record, String.downcase(expected_host))
        end
    end
  end

  @doc """
  Verifies that `bytes` begins with a valid RFC 4253 `SSH-2.0-...` banner line.

  Returns `:ok`, `:more` (line not yet terminated by `\\n`), or `{:error, reason}`.
  """
  @spec validate_ssh_banner(binary()) :: :ok | :more | {:error, atom()}
  def validate_ssh_banner(bytes) when is_binary(bytes) do
    case :binary.match(bytes, "\n") do
      {pos, 1} when pos <= @max_ssh_banner ->
        line = binary_part(bytes, 0, pos) |> String.trim_trailing("\r")

        if String.starts_with?(line, "SSH-2.0-") and byte_size(line) > 8 and
             printable_ascii?(line) do
          :ok
        else
          {:error, :not_ssh_banner}
        end

      {_, _} ->
        {:error, :ssh_banner_too_long}

      :nomatch ->
        cond do
          byte_size(bytes) > @max_ssh_banner ->
            {:error, :ssh_banner_too_long}

          byte_size(bytes) >= 8 and not String.starts_with?(bytes, "SSH-2.0-") ->
            {:error, :not_ssh_banner}

          byte_size(bytes) > 0 and not String.starts_with?("SSH-2.0-", bytes) and
              byte_size(bytes) < 8 ->
            {:error, :not_ssh_banner}

          true ->
            :more
        end
    end
  end

  defp parse_client_hello_sni(
         <<1::8, hs_len::24, hs_body::binary-size(hs_len), _::binary>>,
         expected_host
       ) do
    with <<_ver::16, _rand::binary-size(32), sid_len::8, _sid::binary-size(sid_len),
           cs_len::16, _cs::binary-size(cs_len), comp_len::8, _comp::binary-size(comp_len),
           ext_len::16, exts::binary-size(ext_len)>> <- hs_body do
      case extract_sni(exts) do
        {:ok, sni} ->
          if String.downcase(sni) == expected_host do
            :ok
          else
            {:error, :sni_mismatch}
          end

        :none ->
          {:error, :missing_sni}

        {:error, reason} ->
          {:error, reason}
      end
    else
      _ -> {:error, :invalid_tls_hello}
    end
  end

  defp parse_client_hello_sni(_, _), do: {:error, :not_tls_client_hello}

  defp extract_sni(<<>>), do: :none

  defp extract_sni(<<0::16, len::16, body::binary-size(len), _rest::binary>>) do
    case body do
      <<list_len::16, list::binary-size(list_len)>> ->
        extract_sni_host(list)

      _ ->
        {:error, :invalid_sni}
    end
  end

  defp extract_sni(<<_type::16, len::16, _body::binary-size(len), rest::binary>>) do
    extract_sni(rest)
  end

  defp extract_sni(_), do: {:error, :invalid_tls_hello}

  defp extract_sni_host(<<>>), do: :none

  defp extract_sni_host(<<0::8, name_len::16, name::binary-size(name_len), _rest::binary>>)
       when name_len > 0 do
    {:ok, name}
  end

  defp extract_sni_host(<<_kind::8, len::16, _val::binary-size(len), rest::binary>>) do
    extract_sni_host(rest)
  end

  defp extract_sni_host(_), do: {:error, :invalid_sni}

  defp parse_proto("tls"), do: {:ok, :tls}
  defp parse_proto("ssh"), do: {:ok, :ssh}
  defp parse_proto(:tls), do: {:ok, :tls}
  defp parse_proto(:ssh), do: {:ok, :ssh}
  defp parse_proto(_), do: {:error, :invalid_proto}

  defp parse_port(nil, :tls), do: {:ok, 443}
  defp parse_port(nil, :ssh), do: {:ok, 22}

  defp parse_port(port, _proto) when is_integer(port) and port >= 1 and port <= 65_535,
    do: {:ok, port}

  defp parse_port(port, proto) when is_binary(port) do
    case Integer.parse(port) do
      {n, ""} -> parse_port(n, proto)
      _ -> {:error, :invalid_port}
    end
  end

  defp parse_port(_, _), do: {:error, :invalid_port}

  defp normalize_host(host) when is_binary(host) do
    host = host |> String.trim() |> String.downcase() |> String.trim_trailing(".")

    cond do
      host == "" or byte_size(host) > 253 ->
        {:error, :invalid_host}

      not valid_hostname?(host) ->
        {:error, :invalid_host}

      not allow_loopback?() and match?({:ok, _}, :inet.parse_address(String.to_charlist(host))) ->
        {:error, :ip_literal_not_allowed}

      true ->
        {:ok, host}
    end
  end

  defp normalize_host(_), do: {:error, :invalid_host}

  defp valid_hostname?(host) do
    labels = String.split(host, ".")

    Enum.all?(labels, fn label ->
      byte_size(label) in 1..63 and
        not String.starts_with?(label, "-") and
        not String.ends_with?(label, "-") and
        label
        |> :binary.bin_to_list()
        |> Enum.all?(fn ch ->
          ch in ?a..?z or ch in ?0..?9 or ch == ?-
        end)
    end)
  end

  defp check_port_allowed(port) do
    if port in allowed_ports(), do: :ok, else: {:error, :port_not_allowed}
  end

  defp check_host_allowed(host) do
    case allowed_hosts() do
      :any ->
        :ok

      rules ->
        if Enum.any?(rules, &host_matches?(host, &1)),
          do: :ok,
          else: {:error, :host_not_allowed}
    end
  end

  defp host_matches?(host, "." <> suffix), do: String.ends_with?(host, "." <> suffix)
  defp host_matches?(host, exact), do: host == exact

  defp printable_ascii?(bin) do
    bin
    |> :binary.bin_to_list()
    |> Enum.all?(fn ch -> ch >= 0x20 and ch <= 0x7E end)
  end

  defp cfg, do: Application.get_env(:refmd, :git_relay, [])
end
