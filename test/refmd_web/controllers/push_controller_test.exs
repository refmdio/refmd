defmodule RefmdWeb.PushControllerTest do
  use RefmdWeb.ConnCase, async: false

  alias Refmd.{AccountsFixtures, Push}

  setup do
    prev_pub = Application.get_env(:refmd, :vapid_public_key)
    prev_priv = Application.get_env(:refmd, :vapid_private_key)
    prev_sub = Application.get_env(:refmd, :vapid_subject)
    prev_transport = Application.get_env(:refmd, :push_transport)
    prev_sync = Application.get_env(:refmd, :push_sync)

    on_exit(fn ->
      for {key, val} <- [
            vapid_public_key: prev_pub,
            vapid_private_key: prev_priv,
            vapid_subject: prev_sub,
            push_transport: prev_transport,
            push_sync: prev_sync
          ] do
        if is_nil(val),
          do: Application.delete_env(:refmd, key),
          else: Application.put_env(:refmd, key, val)
      end
    end)

    :ok
  end

  defp authed_conn(conn, user) do
    conn
    |> Phoenix.ConnTest.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
    |> put_req_header("sec-fetch-site", "same-origin")
    |> put_req_header("accept", "application/json")
  end

  test "serves VAPID config when enabled/disabled and validates push subscriptions" do
    user = AccountsFixtures.user_fixture()

    Application.put_env(:refmd, :vapid_public_key, "   ")
    assert Push.vapid_public_key() == nil

    Application.put_env(:refmd, :vapid_public_key, "  test-vapid-pub-key  ")
    assert Push.vapid_public_key() == "test-vapid-pub-key"

    assert build_conn()
           |> authed_conn(user)
           |> get("/api/push/vapid-key")
           |> json_response(200) == %{"enabled" => true, "public_key" => "test-vapid-pub-key"}

    assert {:error, :invalid_subscription} = Push.subscribe(user.id, %{})
    assert {:error, :invalid_subscription} = Push.unsubscribe(user.id, nil)

    assert build_conn()
           |> authed_conn(user)
           |> post("/api/push/subscriptions", %{})
           |> json_response(422) == %{"error" => "invalid_subscription"}

    # Register two subscriptions and unsubscribe one to exercise remaining list update
    sub1 = %{
      "endpoint" => "https://push.example/1",
      "keys" => %{
        "p256dh" => String.duplicate("a", 32),
        "auth" => String.duplicate("b", 16)
      }
    }

    sub2 = %{
      "endpoint" => "https://push.example/2",
      "keys" => %{
        "p256dh" => String.duplicate("c", 32),
        "auth" => String.duplicate("d", 16)
      }
    }

    assert :ok = Push.subscribe(user.id, sub1)
    assert :ok = Push.subscribe(user.id, sub2)

    assert %{"status" => "unsubscribed"} =
             build_conn()
             |> authed_conn(user)
             |> delete("/api/push/subscriptions", %{"endpoint" => "https://push.example/1"})
             |> json_response(200)

    assert %{"error" => "missing_endpoint"} =
             build_conn()
             |> authed_conn(user)
             |> delete("/api/push/subscriptions", %{"endpoint" => 123})
             |> json_response(400)

    assert [%{endpoint: "https://push.example/2"}] = Push.list(user.id)
    assert :ok = Push.unsubscribe(user.id, "https://push.example/2")
  end

  test "signs RFC 8292 ES256 VAPID wakeup requests and prunes 410 Gone subscriptions" do
    account_id = :crypto.strong_rand_bytes(16)
    user = AccountsFixtures.user_fixture()
    {:ok, _user} = Refmd.Accounts.bind_account(user, account_id)

    {pub_point, priv_scalar} = :crypto.generate_key(:ecdh, :secp256r1)
    pub_b64 = Base.url_encode64(pub_point, padding: false)
    priv_b64 = Base.url_encode64(priv_scalar, padding: false)

    Application.put_env(:refmd, :vapid_public_key, pub_b64)
    Application.put_env(:refmd, :vapid_private_key, priv_b64)
    Application.put_env(:refmd, :vapid_subject, "mailto:push@refmd.example")
    Application.put_env(:refmd, :push_sync, true)

    sub_ok = %{
      "endpoint" => "https://push.example:8443/w/live",
      "keys" => %{"p256dh" => String.duplicate("p", 32), "auth" => String.duplicate("q", 16)}
    }

    sub_gone = %{
      "endpoint" => "https://push.example/w/gone",
      "keys" => %{"p256dh" => String.duplicate("r", 32), "auth" => String.duplicate("s", 16)}
    }

    assert :ok = Push.subscribe(user.id, sub_ok)
    assert :ok = Push.subscribe(user.id, sub_gone)

    test_pid = self()

    Application.put_env(:refmd, :push_transport, fn endpoint, headers ->
      send(test_pid, {:push_sent, endpoint, Map.new(headers)})

      if String.ends_with?(endpoint, "/gone") do
        {:ok, %{status: 410}}
      else
        {:ok, %{status: 201}}
      end
    end)

    assert :ok = Push.notify_account(account_id)

    assert_receive {:push_sent, "https://push.example:8443/w/live", headers_ok}
    assert_receive {:push_sent, "https://push.example/w/gone", _headers_gone}

    # Verify RFC 8292 ES256 JWT signature & claims against generated P-256 public key.
    assert "vapid t=" <> rest = headers_ok["authorization"]
    [jwt, "k=" <> got_pub] = String.split(rest, ", ")
    assert got_pub == pub_b64
    [hdr_b64, claims_b64, sig_b64] = String.split(jwt, ".")

    assert %{"alg" => "ES256", "typ" => "JWT"} =
             JSON.decode!(Base.url_decode64!(hdr_b64, padding: false))

    claims = JSON.decode!(Base.url_decode64!(claims_b64, padding: false))
    assert claims["aud"] == "https://push.example:8443"
    assert claims["sub"] == "mailto:push@refmd.example"
    assert is_integer(claims["exp"])

    <<r::unsigned-big-size(256), s::unsigned-big-size(256)>> =
      Base.url_decode64!(sig_b64, padding: false)

    der_sig = :public_key.der_encode(:"ECDSA-Sig-Value", {:"ECDSA-Sig-Value", r, s})

    assert :crypto.verify(
             :ecdsa,
             :sha256,
             hdr_b64 <> "." <> claims_b64,
             der_sig,
             [pub_point, :secp256r1]
           )

    # 410 Gone subscription was pruned automatically; 201 subscription remains.
    assert [%{endpoint: "https://push.example:8443/w/live"}] = Push.list(user.id)

    # Edge cases: invalid UUIDs, disabled VAPID no-op, default subject, and invalid VAPID key/endpoint.
    assert Push.list("not-a-uuid") == []
    assert Push.list(nil) == []

    assert {:error, :invalid_subscription} =
             Push.unsubscribe("not-a-uuid", "https://push.example/1")

    assert {:error, :invalid_subscription} = Push.unsubscribe(user.id, nil)
    assert :ok = Push.notify_account("short")
    assert :ok = Push.notify_account(:crypto.strong_rand_bytes(16))
    assert :ok = Push.notify_user(nil)

    assert {:error, :invalid_vapid_key} =
             Push.build_vapid_authorization(
               "http://insecure.example/w",
               pub_b64,
               priv_b64,
               "mailto:x@example"
             )

    assert {:error, :invalid_vapid_key} =
             Push.build_vapid_authorization(
               "https://push.example/w",
               pub_b64,
               "dG9vLXNob3J0",
               "mailto:x@example"
             )

    Application.delete_env(:refmd, :vapid_subject)
    assert String.starts_with?(Push.vapid_subject(), "mailto:noreply@")

    Application.delete_env(:refmd, :vapid_public_key)
    refute Push.delivery_enabled?()
    assert :ok = Push.notify_account(account_id)
  end
end
