defmodule RefmdWeb.GitRelayTest do
  use RefmdWeb.ConnCase, async: false

  import Refmd.AccountsFixtures

  alias Refmd.GitRelay.Policy
  alias RefmdWeb.GitRelay.{Limits, Socket, Token}

  defp signed_in(user) do
    build_conn()
    |> Phoenix.ConnTest.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
  end

  defp tls_client_hello(host) do
    host_len = byte_size(host)
    sni_entry = <<0::8, host_len::16, host::binary>>
    sni_list = <<byte_size(sni_entry)::16, sni_entry::binary>>
    sni_ext = <<0::16, byte_size(sni_list)::16, sni_list::binary>>
    exts = <<byte_size(sni_ext)::16, sni_ext::binary>>

    body =
      <<0x03, 0x03>> <>
        :binary.copy(<<0xAA>>, 32) <>
        <<0::8>> <>
        <<2::16, 0x13, 0x01>> <>
        <<1::8, 0::8>> <>
        exts

    hs = <<1::8, byte_size(body)::24, body::binary>>
    <<22::8, 0x03, 0x01, byte_size(hs)::16, hs::binary>>
  end

  describe "Policy SSRF and target validation" do
    test "rejects private, loopback, link-local, multicast, and IPv4-mapped IPv6 addresses" do
      blocked = [
        {0, 0, 0, 0},
        {10, 0, 0, 1},
        {100, 64, 0, 1},
        {127, 0, 0, 1},
        {169, 254, 169, 254},
        {172, 16, 0, 1},
        {172, 31, 255, 254},
        {192, 168, 1, 1},
        {224, 0, 0, 1},
        {255, 255, 255, 255},
        {0, 0, 0, 0, 0, 0, 0, 0},
        {0, 0, 0, 0, 0, 0, 0, 1},
        {0xFC00, 0, 0, 0, 0, 0, 0, 1},
        {0xFD12, 0, 0, 0, 0, 0, 0, 1},
        {0xFE80, 0, 0, 0, 0, 0, 0, 1},
        {0xFF02, 0, 0, 0, 0, 0, 0, 1},
        # ::ffff:127.0.0.1 and ::ffff:169.254.169.254
        {0, 0, 0, 0, 0, 0xFFFF, 0x7F00, 0x0001},
        {0, 0, 0, 0, 0, 0xFFFF, 0xA9FE, 0xA9FE},
        # NAT64 64:ff9b::10.0.0.1
        {0x0064, 0xFF9B, 0, 0, 0, 0, 0x0A00, 0x0001}
      ]

      for ip <- blocked do
        refute Policy.public_ip?(ip), "expected #{inspect(ip)} to be blocked"
      end

      assert Policy.public_ip?({140, 82, 121, 4})
      assert Policy.public_ip?({1, 1, 1, 1})
      assert Policy.public_ip?({0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111})
    end

    test "validates host, port, and protocol" do
      assert {:ok, %{host: "github.com", port: 443, proto: :tls}} =
               Policy.validate_target("GitHub.com", nil, "tls")

      assert {:ok, %{host: "github.com", port: 22, proto: :ssh}} =
               Policy.validate_target("github.com", 22, "ssh")

      assert {:error, :port_not_allowed} = Policy.validate_target("github.com", 25, "tls")
      assert {:error, :invalid_proto} = Policy.validate_target("github.com", 443, "smtp")
      assert {:error, :ip_literal_not_allowed} = Policy.validate_target("127.0.0.1", 443, "tls")
      assert {:error, :invalid_host} = Policy.validate_target("bad host!", 443, "tls")
    end

    test "validates TLS ClientHello + SNI without decrypting" do
      hello = tls_client_hello("github.com")
      assert :ok = Policy.validate_tls_client_hello(hello, "github.com")
      assert :ok = Policy.validate_tls_client_hello(hello, "GitHub.com")
      assert {:error, :sni_mismatch} = Policy.validate_tls_client_hello(hello, "gitlab.com")
      assert :more = Policy.validate_tls_client_hello(binary_part(hello, 0, 10), "github.com")

      assert {:error, :not_tls_client_hello} =
               Policy.validate_tls_client_hello("GET / HTTP/1.1\r\n\r\n", "github.com")
    end

    test "validates SSH-2.0 banners without decrypting" do
      assert :ok = Policy.validate_ssh_banner("SSH-2.0-refmd-git_0.1\r\n")
      assert :more = Policy.validate_ssh_banner("SSH-2.0-refmd")
      assert {:error, :not_ssh_banner} = Policy.validate_ssh_banner("EHLO evil.example\r\n")
      assert {:error, :not_ssh_banner} = Policy.validate_ssh_banner("SSH-1.99-old\r\n")
    end
  end

  describe "POST /api/git-relay/token" do
    test "requires authenticated user" do
      assert build_conn()
             |> post(~p"/api/git-relay/token", %{host: "github.com", port: 443, proto: "tls"})
             |> json_response(401)
    end

    test "issues single-use signed token for authenticated user and rejects replay" do
      account = :crypto.strong_rand_bytes(16)
      user = bound_user_fixture(account)

      body =
        signed_in(user)
        |> post(~p"/api/git-relay/token", %{host: "github.com", port: 443, proto: "tls"})
        |> json_response(200)

      assert is_binary(body["token"])
      assert String.ends_with?(body["url"], "/api/git-relay/connect")
      assert body["expires_in"] == 60

      assert {:ok, claims} = Token.verify_and_consume(body["token"])
      assert claims.user_id == user.id
      assert claims.host == "github.com"
      assert claims.port == 443
      assert claims.proto == :tls

      # Single-use: second consume must fail as replayed.
      assert {:error, :replayed} = Token.verify_and_consume(body["token"])
    end

    test "rejects disallowed ports and invalid protocols" do
      account = :crypto.strong_rand_bytes(16)
      user = bound_user_fixture(account)

      assert signed_in(user)
             |> post(~p"/api/git-relay/token", %{host: "github.com", port: 25, proto: "tls"})
             |> json_response(422)
    end
  end

  describe "Socket relay framing over loopback TCP" do
    test "enforces TLS ClientHello+SNI before forwarding bytes to upstream" do
      {:ok, listen} =
        :gen_tcp.listen(0, [:binary, active: false, reuseaddr: true, ip: {127, 0, 0, 1}])

      {:ok, port} = :inet.port(listen)

      server_task =
        Task.async(fn ->
          {:ok, sock} = :gen_tcp.accept(listen, 2_000)
          {:ok, data} = :gen_tcp.recv(sock, 0, 2_000)
          :ok = :gen_tcp.send(sock, "SERVER_TLS_REPLY")
          :gen_tcp.close(sock)
          data
        end)

      {:ok, state} =
        Socket.init(%{
          user_id: "user-tls-test",
          host: "github.com",
          port: port,
          proto: :tls,
          ip: {127, 0, 0, 1}
        })

      # Non-TLS or wrong SNI is rejected immediately.
      assert {:stop, :normal, {1008, _}, _} =
               Socket.handle_in({tls_client_hello("evil.example"), opcode: :binary}, state)

      # Matching ClientHello+SNI forwards cleanly and streams upstream reply back.
      hello = tls_client_hello("github.com")
      assert {:ok, state} = Socket.handle_in({hello, opcode: :binary}, state)
      assert ^hello = Task.await(server_task)

      assert_receive {:tcp, tcp, "SERVER_TLS_REPLY"}, 2_000

      assert {:push, {:binary, "SERVER_TLS_REPLY"}, state} =
               Socket.handle_info({:tcp, tcp, "SERVER_TLS_REPLY"}, state)

      assert :ok = Socket.terminate(:normal, state)
      :gen_tcp.close(listen)
    end

    test "enforces SSH-2.0 banners on both server and client" do
      {:ok, listen} =
        :gen_tcp.listen(0, [:binary, active: false, reuseaddr: true, ip: {127, 0, 0, 1}])

      {:ok, port} = :inet.port(listen)

      server_task =
        Task.async(fn ->
          {:ok, sock} = :gen_tcp.accept(listen, 2_000)
          :ok = :gen_tcp.send(sock, "SSH-2.0-OpenSSH_10.0\r\n")
          {:ok, client_banner} = :gen_tcp.recv(sock, 0, 2_000)
          :gen_tcp.close(sock)
          client_banner
        end)

      {:ok, state} =
        Socket.init(%{
          user_id: "user-ssh-test",
          host: "github.com",
          port: port,
          proto: :ssh,
          ip: {127, 0, 0, 1}
        })

      assert_receive {:tcp, tcp, "SSH-2.0-OpenSSH_10.0\r\n"}, 2_000

      assert {:push, {:binary, "SSH-2.0-OpenSSH_10.0\r\n"}, state} =
               Socket.handle_info({:tcp, tcp, "SSH-2.0-OpenSSH_10.0\r\n"}, state)

      assert {:ok, state} =
               Socket.handle_in({"SSH-2.0-refmd-git_0.1\r\n", opcode: :binary}, state)

      assert "SSH-2.0-refmd-git_0.1\r\n" == Task.await(server_task)
      assert :ok = Socket.terminate(:normal, state)
      :gen_tcp.close(listen)
    end

    test "enforces concurrent tunnel limits and releases slot on process exit" do
      uid = "user-limit-#{System.unique_integer([:positive])}"

      pids =
        for _ <- 1..4 do
          pid = spawn(fn -> Process.sleep(:infinity) end)
          assert :ok = Limits.acquire(uid, pid)
          pid
        end

      extra = spawn(fn -> Process.sleep(:infinity) end)
      assert {:error, :too_many_connections} = Limits.acquire(uid, extra)

      Process.exit(hd(pids), :kill)
      Process.sleep(30)
      assert :ok = Limits.acquire(uid, extra)

      Enum.each([extra | tl(pids)], &Process.exit(&1, :kill))
    end
  end
end
