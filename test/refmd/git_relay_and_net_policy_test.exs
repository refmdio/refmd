defmodule Refmd.GitRelayAndNetPolicyTest do
  use ExUnit.Case, async: false
  use ExUnitProperties

  alias Refmd.GitRelay.Policy
  alias Refmd.NetPolicy

  setup do
    prev = Application.get_env(:refmd, :git_relay)
    on_exit(fn -> Application.put_env(:refmd, :git_relay, prev || []) end)
    :ok
  end

  defp build_client_hello(sni_host, opts \\ []) do
    ext_list =
      case sni_host do
        nil ->
          Keyword.get(opts, :extra_exts, <<>>)

        host ->
          sni_entry = <<0::8, byte_size(host)::16, host::binary>>
          sni_body = <<byte_size(sni_entry)::16, sni_entry::binary>>
          sni_ext = <<0::16, byte_size(sni_body)::16, sni_body::binary>>
          Keyword.get(opts, :extra_exts, <<>>) <> sni_ext
      end

    hs_body =
      <<0x03, 0x03, 0::size(32)-unit(8), 0::8, 2::16, 0x13, 0x01, 1::8, 0::8,
        byte_size(ext_list)::16, ext_list::binary>>

    hs_type = Keyword.get(opts, :hs_type, 1)
    handshake = <<hs_type::8, byte_size(hs_body)::24, hs_body::binary>>
    content_type = Keyword.get(opts, :content_type, 22)
    major = Keyword.get(opts, :major, 3)
    minor = Keyword.get(opts, :minor, 1)
    <<content_type::8, major::8, minor::8, byte_size(handshake)::16, handshake::binary>>
  end

  describe "GitRelay.Policy TLS ClientHello SNI BVA & StreamData" do
    test "validates matching SNI (case-insensitive) and skips preceding extensions" do
      dummy_ext = <<0x0017::16, 4::16, 1, 2, 3, 4>>
      hello = build_client_hello("GitHub.COM", extra_exts: dummy_ext)
      assert :ok == Policy.validate_tls_client_hello(hello, "github.com")
      assert {:error, :sni_mismatch} == Policy.validate_tls_client_hello(hello, "gitlab.com")
    end

    test "handles framing boundaries: empty, truncated, oversized, non-ClientHello, missing/invalid SNI" do
      # Empty and <5 byte header -> :more
      assert :more == Policy.validate_tls_client_hello(<<>>, "github.com")
      assert :more == Policy.validate_tls_client_hello(<<22, 3, 1, 0>>, "github.com")

      # Valid header but partial record -> :more
      hello = build_client_hello("github.com")

      assert :more ==
               Policy.validate_tls_client_hello(
                 binary_part(hello, 0, byte_size(hello) - 1),
                 "github.com"
               )

      # Non-handshake content type / invalid TLS version
      assert {:error, :not_tls_client_hello} ==
               Policy.validate_tls_client_hello(
                 build_client_hello("github.com", content_type: 23),
                 "github.com"
               )

      assert {:error, :not_tls_client_hello} ==
               Policy.validate_tls_client_hello(
                 build_client_hello("github.com", major: 2),
                 "github.com"
               )

      assert {:error, :not_tls_client_hello} ==
               Policy.validate_tls_client_hello(
                 build_client_hello("github.com", minor: 5),
                 "github.com"
               )

      # Record length 0 and >16384
      assert {:error, :invalid_tls_hello} ==
               Policy.validate_tls_client_hello(<<22, 3, 1, 0::16>>, "github.com")

      assert {:error, :invalid_tls_hello} ==
               Policy.validate_tls_client_hello(<<22, 3, 1, 16_385::16, 0>>, "github.com")

      # Oversized total buffer (> 16_384 + 5)
      assert {:error, :invalid_tls_hello} ==
               Policy.validate_tls_client_hello(:binary.copy(<<0>>, 16_390), "github.com")

      # Non-ClientHello handshake type (e.g. ServerHello = 2)
      assert {:error, :not_tls_client_hello} ==
               Policy.validate_tls_client_hello(
                 build_client_hello("github.com", hs_type: 2),
                 "github.com"
               )

      # Missing SNI extension
      assert {:error, :missing_sni} ==
               Policy.validate_tls_client_hello(build_client_hello(nil), "github.com")

      # Malformed SNI extension (invalid server_name_list length)
      bad_sni_ext = <<0::16, 3::16, 0, 99, 0>>

      assert {:error, :invalid_sni} ==
               Policy.validate_tls_client_hello(
                 build_client_hello(nil, extra_exts: bad_sni_ext),
                 "github.com"
               )
    end

    property "validate_tls_client_hello never raises on arbitrary binary inputs" do
      check all(bytes <- binary(max_length: 512)) do
        res = Policy.validate_tls_client_hello(bytes, "github.com")
        assert res in [:ok, :more] or match?({:error, _}, res)
      end
    end
  end

  describe "GitRelay.Policy SSH banner BVA & StreamData" do
    test "validates RFC 4253 SSH-2.0 banner boundaries" do
      assert :ok == Policy.validate_ssh_banner("SSH-2.0-OpenSSH_9.6\r\n")
      assert :ok == Policy.validate_ssh_banner("SSH-2.0-git\n")

      # Partial valid prefixes return :more
      assert :more == Policy.validate_ssh_banner("")
      assert :more == Policy.validate_ssh_banner("SSH-")
      assert :more == Policy.validate_ssh_banner("SSH-2.0-OpenSSH")

      # Non-SSH prefix fails immediately even before newline
      assert {:error, :not_ssh_banner} == Policy.validate_ssh_banner("GET / HTTP/1.1\r\n")
      assert {:error, :not_ssh_banner} == Policy.validate_ssh_banner("HTTP")
      assert {:error, :not_ssh_banner} == Policy.validate_ssh_banner("SSH-1.99-old\r\n")
      # Bare "SSH-2.0-\r\n" (missing software version) rejected
      assert {:error, :not_ssh_banner} == Policy.validate_ssh_banner("SSH-2.0-\r\n")
      # Non-printable control byte in banner rejected
      assert {:error, :not_ssh_banner} == Policy.validate_ssh_banner("SSH-2.0-bad\x01\r\n")

      # Exact 255-byte banner (newline at index 255) succeeds; 256 fails
      exact_255 = "SSH-2.0-" <> String.duplicate("a", 255 - 8) <> "\n"
      assert :ok == Policy.validate_ssh_banner(exact_255)

      over_255 = "SSH-2.0-" <> String.duplicate("a", 256 - 8) <> "\n"
      assert {:error, :ssh_banner_too_long} == Policy.validate_ssh_banner(over_255)

      over_255_no_nl = "SSH-2.0-" <> String.duplicate("a", 256 - 8)
      assert {:error, :ssh_banner_too_long} == Policy.validate_ssh_banner(over_255_no_nl)
    end

    property "validate_ssh_banner never raises on arbitrary binary inputs" do
      check all(bytes <- binary(max_length: 300)) do
        res = Policy.validate_ssh_banner(bytes)
        assert res in [:ok, :more] or match?({:error, _}, res)
      end
    end
  end

  describe "GitRelay.Policy target and configuration validation" do
    test "validates proto, port defaults/bounds, hostnames, allowlists, and config flags" do
      Application.put_env(:refmd, :git_relay, enabled: true, url: "wss://relay.example/ws")
      assert Policy.enabled?()
      assert Policy.external_url() == "wss://relay.example/ws"

      Application.put_env(:refmd, :git_relay, enabled: false, url: "")
      refute Policy.enabled?()
      assert Policy.external_url() == nil

      Application.put_env(:refmd, :git_relay,
        allowed_ports: [443, 22],
        allowed_hosts: ["github.com", ".gitlab.com"],
        allow_loopback: false
      )

      assert {:ok, %{host: "github.com", port: 443, proto: :tls}} =
               Policy.validate_target("GitHub.com.", nil, "tls")

      assert {:ok, %{host: "sub.gitlab.com", port: 22, proto: :ssh}} =
               Policy.validate_target("sub.gitlab.com", "22", :ssh)

      assert {:error, :invalid_proto} = Policy.validate_target("github.com", 443, "ftp")
      assert {:error, :invalid_port} = Policy.validate_target("github.com", 0, :tls)
      assert {:error, :invalid_port} = Policy.validate_target("github.com", 65_536, :tls)
      assert {:error, :invalid_port} = Policy.validate_target("github.com", "abc", :tls)
      assert {:error, :port_not_allowed} = Policy.validate_target("github.com", 8443, :tls)
      assert {:error, :host_not_allowed} = Policy.validate_target("bitbucket.org", 443, :tls)
      assert {:error, :invalid_host} = Policy.validate_target("", 443, :tls)
      assert {:error, :invalid_host} = Policy.validate_target("-bad.example", 443, :tls)
      assert {:error, :invalid_host} = Policy.validate_target(nil, 443, :tls)
      assert {:error, :ip_literal_not_allowed} = Policy.validate_target("1.1.1.1", 443, :tls)
    end
  end

  describe "NetPolicy SSRF equivalence partitions and boundaries" do
    test "classifies IPv4 private, reserved, special, and public ranges at exact boundaries" do
      blocked_v4 = [
        {0, 0, 0, 0},
        {0, 255, 255, 255},
        {10, 0, 0, 1},
        {10, 255, 255, 255},
        {100, 64, 0, 0},
        {100, 127, 255, 255},
        {127, 0, 0, 1},
        {127, 255, 255, 254},
        {169, 254, 169, 254},
        {172, 16, 0, 0},
        {172, 31, 255, 255},
        {192, 0, 0, 1},
        {192, 0, 2, 1},
        {192, 168, 0, 1},
        {198, 18, 0, 1},
        {198, 19, 255, 254},
        {198, 51, 100, 1},
        {203, 0, 113, 1},
        {224, 0, 0, 1},
        {240, 0, 0, 1},
        {255, 255, 255, 255}
      ]

      allowed_v4 = [
        {1, 1, 1, 1},
        {8, 8, 8, 8},
        {100, 63, 255, 255},
        {100, 128, 0, 0},
        {172, 15, 255, 255},
        {172, 32, 0, 0},
        {198, 17, 255, 255},
        {198, 20, 0, 0},
        {223, 255, 255, 254}
      ]

      for ip <- blocked_v4 do
        refute NetPolicy.public_ip?(ip), "expected #{inspect(ip)} to be blocked"
      end

      for ip <- allowed_v4 do
        assert NetPolicy.public_ip?(ip), "expected #{inspect(ip)} to be public"
      end

      assert NetPolicy.allowed_ip?({127, 0, 0, 1}, allow_loopback: true)
      refute NetPolicy.allowed_ip?({10, 0, 0, 1}, allow_loopback: true)
    end

    test "classifies IPv6, IPv4-mapped IPv6, and NAT64 prefixes" do
      blocked_v6 = [
        {0, 0, 0, 0, 0, 0, 0, 0},
        {0, 0, 0, 0, 0, 0, 0, 1},
        {0xFC00, 0, 0, 0, 0, 0, 0, 1},
        {0xFD12, 0x3456, 0, 0, 0, 0, 0, 1},
        {0xFE80, 0, 0, 0, 0, 0, 0, 1},
        {0xFF02, 0, 0, 0, 0, 0, 0, 1},
        {0x2001, 0x0DB8, 0, 0, 0, 0, 0, 1},
        {0x0100, 0, 0, 0, 0, 0, 0, 1},
        # IPv4-mapped loopback & RFC1918
        {0, 0, 0, 0, 0, 0xFFFF, 0x7F00, 0x0001},
        {0, 0, 0, 0, 0, 0xFFFF, 0x0A00, 0x0001},
        # NAT64 64:ff9b::/96 wrapping loopback & RFC1918
        {0x0064, 0xFF9B, 0, 0, 0, 0, 0x7F00, 0x0001},
        {0x0064, 0xFF9B, 0, 0, 0, 0, 0xC0A8, 0x0101}
      ]

      allowed_v6 = [
        {0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111},
        # IPv4-mapped public 1.1.1.1
        {0, 0, 0, 0, 0, 0xFFFF, 0x0101, 0x0101},
        # NAT64 wrapping public 8.8.8.8
        {0x0064, 0xFF9B, 0, 0, 0, 0, 0x0808, 0x0808}
      ]

      for ip <- blocked_v6 do
        refute NetPolicy.public_ip?(ip), "expected #{inspect(ip)} to be blocked"
      end

      for ip <- allowed_v6 do
        assert NetPolicy.public_ip?(ip), "expected #{inspect(ip)} to be public"
      end

      assert NetPolicy.allowed_ip?({0, 0, 0, 0, 0, 0, 0, 1}, allow_loopback: true)
      assert NetPolicy.allowed_ip?({0, 0, 0, 0, 0, 0xFFFF, 0x7F00, 0x0001}, allow_loopback: true)
    end

    test "screens local hostnames, host literals, and direct IP resolution" do
      assert NetPolicy.local_hostname?("localhost")
      assert NetPolicy.local_hostname?("app.LOCALHOST")
      assert NetPolicy.local_hostname?("localhost.")
      assert NetPolicy.local_hostname?("printer.local")
      assert NetPolicy.local_hostname?("db.internal")
      refute NetPolicy.local_hostname?("refmd.io")

      assert NetPolicy.loopback_hostname?("localhost")
      assert NetPolicy.loopback_hostname?("a.b.localhost")
      refute NetPolicy.loopback_hostname?("printer.local")

      refute NetPolicy.allowed_host_literal?("127.0.0.1")
      assert NetPolicy.allowed_host_literal?("127.0.0.1", allow_loopback: true)
      refute NetPolicy.allowed_host_literal?("[::1]")
      assert NetPolicy.allowed_host_literal?("[::1]", allow_loopback: true)
      assert NetPolicy.allowed_host_literal?("1.1.1.1")
      assert NetPolicy.allowed_host_literal?("example.com")

      assert {:ok, {1, 1, 1, 1}} = NetPolicy.resolve_and_validate("1.1.1.1")
      assert {:error, :blocked_ip} = NetPolicy.resolve_and_validate("127.0.0.1")

      assert {:ok, {127, 0, 0, 1}} =
               NetPolicy.resolve_and_validate("127.0.0.1", allow_loopback: true)
    end
  end

  describe "GitRelay.Socket WebSock boundary callbacks" do
    test "enforces binary-only frames, 64 MiB transfer cap, timeouts, and tcp close/error handling" do
      alias RefmdWeb.GitRelay.Socket

      state = %Socket{
        user_id: "u1",
        host: "github.com",
        port: 443,
        proto: :tls,
        tcp: :fake_tcp,
        client_verified: true,
        server_verified: true,
        total_bytes: 0
      }

      assert {:stop, :normal, {1003, _}, _} = Socket.handle_in({"hi", opcode: :text}, state)

      over_state = %{state | total_bytes: 64 * 1024 * 1024}

      assert {:stop, :normal, {1009, _}, _} =
               Socket.handle_in({<<1>>, opcode: :binary}, over_state)

      assert {:stop, :normal, {1009, _}, _} =
               Socket.handle_info({:tcp, :fake_tcp, <<1>>}, over_state)

      assert {:stop, :normal, {1000, _}, %{tcp: nil}} =
               Socket.handle_info({:tcp_closed, :fake_tcp}, state)

      assert {:stop, :normal, {1011, _}, %{tcp: nil}} =
               Socket.handle_info({:tcp_error, :fake_tcp, :econnreset}, state)

      assert {:stop, :normal, {1000, _}, _} = Socket.handle_info(:max_duration, state)
      assert {:stop, :normal, {1000, _}, _} = Socket.handle_info(:idle_timeout, state)
      assert {:ok, ^state} = Socket.handle_info(:unexpected, state)
      assert :ok = Socket.terminate(:normal, %{tcp: nil})
    end
  end
end
