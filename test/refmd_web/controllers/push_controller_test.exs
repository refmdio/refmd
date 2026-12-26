defmodule RefmdWeb.PushControllerTest do
  use RefmdWeb.ConnCase, async: false

  alias Refmd.{AccountsFixtures, Push}

  setup do
    prev_vapid = Application.get_env(:refmd, :vapid_public_key)

    on_exit(fn ->
      if is_nil(prev_vapid),
        do: Application.delete_env(:refmd, :vapid_public_key),
        else: Application.put_env(:refmd, :vapid_public_key, prev_vapid)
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
    assert :ok = Push.unsubscribe(user.id, "https://push.example/1")
    assert [%{endpoint: "https://push.example/2"}] = Push.list(user.id)
    assert :ok = Push.unsubscribe(user.id, "https://push.example/2")
  end
end
