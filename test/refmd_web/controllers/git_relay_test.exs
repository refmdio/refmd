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

  describe "GitRelayController disabled, external URL, and origin/subprotocol guards" do
    test "returns 422 for IP literal, 401 without token, 404 when disabled, and 403 on bad origin/subprotocol" do
      prev_git = Application.get_env(:refmd, :git_relay)
      on_exit(fn -> Application.put_env(:refmd, :git_relay, prev_git || []) end)

      user = user_fixture()

      assert signed_in(user)
             |> post("/api/git-relay/token", %{"host" => "127.0.0.1", "proto" => "tls"})
             |> json_response(422)

      assert build_conn() |> get("/api/git-relay/connect") |> response(401)

      Application.put_env(:refmd, :git_relay, enabled: false)

      assert signed_in(user)
             |> post("/api/git-relay/token", %{"host" => "github.com", "proto" => "tls"})
             |> json_response(404)

      assert build_conn() |> get("/api/git-relay/connect") |> json_response(404)

      Application.put_env(:refmd, :git_relay,
        enabled: true,
        url: "wss://relay.example:8443/ws"
      )

      resp =
        signed_in(user)
        |> post("/api/git-relay/token", %{"host" => "github.com", "proto" => "tls"})
        |> json_response(200)

      assert resp["url"] == "wss://relay.example:8443/ws"

      assert build_conn()
             |> put_req_header("origin", "https://evil.example")
             |> put_req_header("sec-websocket-protocol", "refmd-git-relay.badtoken")
             |> get("/api/git-relay/connect")
             |> json_response(403)

      assert build_conn()
             |> put_req_header("sec-websocket-protocol", "refmd-git-relay.badtoken")
             |> get("/api/git-relay/connect")
             |> json_response(403)
    end

    test "Socket handles tunnel limit, unreachable upstream, partial handshake buffering, bad SSH banners, and send failure" do
      # Default pid \\ self() acquire
      assert :ok = Limits.acquire("sock-self-#{System.unique_integer([:positive])}")

      # 1. Tunnel limit exceeded in init -> 1008
      uid = "sock-limit-#{System.unique_integer([:positive])}"

      pids =
        for _ <- 1..4 do
          pid = spawn(fn -> Process.sleep(:infinity) end)
          assert :ok = Limits.acquire(uid, pid)
          pid
        end

      on_exit(fn -> Enum.each(pids, &Process.exit(&1, :kill)) end)

      assert {:stop, :normal, {1008, "too many concurrent relay tunnels"}, _} =
               Socket.init(%{
                 user_id: uid,
                 host: "localhost",
                 port: 443,
                 proto: :tls,
                 ip: {127, 0, 0, 1}
               })

      # 2. Unreachable upstream -> 1011
      {:ok, closed_listen} = :gen_tcp.listen(0, [:binary, ip: {127, 0, 0, 1}, active: false])
      {:ok, closed_port} = :inet.port(closed_listen)
      :gen_tcp.close(closed_listen)

      assert {:stop, :normal, {1011, "upstream connection failed"}, _} =
               Socket.init(%{
                 user_id: "sock-unreach-#{System.unique_integer([:positive])}",
                 host: "localhost",
                 port: closed_port,
                 proto: :tls,
                 ip: {127, 0, 0, 1}
               })

      # 3. TLS partial ClientHello (:more), complete ClientHello -> :open forwarding, and closed upstream send error
      {:ok, tls_listen} = :gen_tcp.listen(0, [:binary, ip: {127, 0, 0, 1}, active: false])
      {:ok, tls_port} = :inet.port(tls_listen)

      hello = tls_client_hello("github.com")
      expected = hello <> "more-data"

      tls_server =
        Task.async(fn ->
          {:ok, sock} = :gen_tcp.accept(tls_listen, 2_000)
          {:ok, data} = :gen_tcp.recv(sock, byte_size(expected), 2_000)
          :gen_tcp.close(sock)
          data
        end)

      {:ok, state} =
        Socket.init(%{
          user_id: "sock-tls-#{System.unique_integer([:positive])}",
          host: "github.com",
          port: tls_port,
          proto: :tls,
          ip: {127, 0, 0, 1}
        })

      part1 = binary_part(hello, 0, 8)
      part2 = binary_part(hello, 8, byte_size(hello) - 8)

      assert {:ok, state} = Socket.handle_in({part1, opcode: :binary}, state)
      assert {:ok, state} = Socket.handle_in({part2, opcode: :binary}, state)
      assert {:ok, state} = Socket.handle_in({"more-data", opcode: :binary}, state)
      assert Task.await(tls_server) == expected

      :gen_tcp.close(state.tcp)

      assert {:stop, :normal, {1011, "upstream send failed"}, _} =
               Socket.handle_in({"after-close", opcode: :binary}, state)

      :gen_tcp.close(tls_listen)

      # 4. SSH partial client banner (:more), invalid client banner (1008), and invalid server banner (1008)
      {:ok, ssh_listen} = :gen_tcp.listen(0, [:binary, ip: {127, 0, 0, 1}, active: false])
      {:ok, ssh_port} = :inet.port(ssh_listen)

      ssh_server =
        Task.async(fn ->
          {:ok, sock} = :gen_tcp.accept(ssh_listen, 2_000)
          :gen_tcp.send(sock, "NOT-SSH-SERVER\r\n")
          sock
        end)

      {:ok, ssh_state} =
        Socket.init(%{
          user_id: "sock-ssh-#{System.unique_integer([:positive])}",
          host: "github.com",
          port: ssh_port,
          proto: :ssh,
          ip: {127, 0, 0, 1}
        })

      # Partial client banner buffers (:more)
      assert {:ok, ssh_state} = Socket.handle_in({"SSH-2.0-part", opcode: :binary}, ssh_state)

      # Non-SSH upstream banner closes with 1008
      assert_receive {:tcp, tcp, "NOT-SSH-SERVER\r\n"}, 2_000

      assert {:stop, :normal, {1008, "upstream is not an SSH-2.0 server"}, _} =
               Socket.handle_info({:tcp, tcp, "NOT-SSH-SERVER\r\n"}, ssh_state)

      # Invalid client banner closes with 1008
      assert {:stop, :normal, {1008, "invalid SSH client banner"}, _} =
               Socket.handle_in({"EHLO evil\r\n", opcode: :binary}, %{
                 ssh_state
                 | client_buf: ""
               })

      server_sock = Task.await(ssh_server)
      :gen_tcp.close(server_sock)
      :gen_tcp.close(ssh_listen)
    end

    test "enforces binary-only frames, 64 MiB transfer cap, timeouts, and tcp close/error handling" do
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
