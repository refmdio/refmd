defmodule Refmd.GitRelay.PolicyTest do
  use ExUnit.Case, async: false
  use ExUnitProperties

  alias Refmd.GitRelay.Policy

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

  describe "validate_tls_client_hello/2" do
    test "validates matching SNI case-insensitively and skips preceding extensions" do
      dummy_ext = <<0x0017::16, 4::16, 1, 2, 3, 4>>
      hello = build_client_hello("GitHub.COM", extra_exts: dummy_ext)
      assert :ok == Policy.validate_tls_client_hello(hello, "github.com")
      assert {:error, :sni_mismatch} == Policy.validate_tls_client_hello(hello, "gitlab.com")
    end

    test "enforces TLS record framing boundaries, handshake types, and SNI extension validity" do
      assert :more == Policy.validate_tls_client_hello(<<>>, "github.com")
      assert :more == Policy.validate_tls_client_hello(<<22, 3, 1, 0>>, "github.com")

      hello = build_client_hello("github.com")

      assert :more ==
               Policy.validate_tls_client_hello(
                 binary_part(hello, 0, byte_size(hello) - 1),
                 "github.com"
               )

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

      assert {:error, :invalid_tls_hello} ==
               Policy.validate_tls_client_hello(<<22, 3, 1, 0::16>>, "github.com")

      assert {:error, :invalid_tls_hello} ==
               Policy.validate_tls_client_hello(<<22, 3, 1, 16_385::16, 0>>, "github.com")

      assert {:error, :invalid_tls_hello} ==
               Policy.validate_tls_client_hello(:binary.copy(<<0>>, 16_390), "github.com")

      assert {:error, :not_tls_client_hello} ==
               Policy.validate_tls_client_hello(
                 build_client_hello("github.com", hs_type: 2),
                 "github.com"
               )

      assert {:error, :missing_sni} ==
               Policy.validate_tls_client_hello(build_client_hello(nil), "github.com")

      bad_sni_ext = <<0::16, 3::16, 0, 99, 0>>

      assert {:error, :invalid_sni} ==
               Policy.validate_tls_client_hello(
                 build_client_hello(nil, extra_exts: bad_sni_ext),
                 "github.com"
               )
    end

    property "never raises on arbitrary binary inputs" do
      check all(bytes <- binary(max_length: 512)) do
        res = Policy.validate_tls_client_hello(bytes, "github.com")
        assert res in [:ok, :more] or match?({:error, _}, res)
      end
    end
  end

  describe "validate_ssh_banner/1" do
    test "enforces RFC 4253 SSH-2.0 prefix, printable ASCII, and 255-byte banner length limit" do
      assert :ok == Policy.validate_ssh_banner("SSH-2.0-OpenSSH_9.6\r\n")
      assert :ok == Policy.validate_ssh_banner("SSH-2.0-git\n")

      assert :more == Policy.validate_ssh_banner("")
      assert :more == Policy.validate_ssh_banner("SSH-")
      assert :more == Policy.validate_ssh_banner("SSH-2.0-OpenSSH")

      assert {:error, :not_ssh_banner} == Policy.validate_ssh_banner("GET / HTTP/1.1\r\n")
      assert {:error, :not_ssh_banner} == Policy.validate_ssh_banner("HTTP")
      assert {:error, :not_ssh_banner} == Policy.validate_ssh_banner("SSH-1.99-old\r\n")
      assert {:error, :not_ssh_banner} == Policy.validate_ssh_banner("SSH-2.0-\r\n")
      assert {:error, :not_ssh_banner} == Policy.validate_ssh_banner("SSH-2.0-bad\x01\r\n")

      exact_255 = "SSH-2.0-" <> String.duplicate("a", 255 - 8) <> "\n"
      assert :ok == Policy.validate_ssh_banner(exact_255)

      over_255 = "SSH-2.0-" <> String.duplicate("a", 256 - 8) <> "\n"
      assert {:error, :ssh_banner_too_long} == Policy.validate_ssh_banner(over_255)

      over_255_no_nl = "SSH-2.0-" <> String.duplicate("a", 256 - 8)
      assert {:error, :ssh_banner_too_long} == Policy.validate_ssh_banner(over_255_no_nl)
    end

    property "never raises on arbitrary binary inputs" do
      check all(bytes <- binary(max_length: 300)) do
        res = Policy.validate_ssh_banner(bytes)
        assert res in [:ok, :more] or match?({:error, _}, res)
      end
    end
  end

  describe "validate_target/3 and configuration helpers" do
    test "validates protocols, port bounds, hostname allowlists, and rejects IP literals" do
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
end
