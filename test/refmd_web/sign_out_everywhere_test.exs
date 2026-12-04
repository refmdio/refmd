defmodule RefmdWeb.SignOutEverywhereTest do
  use RefmdWeb.ChannelCase, async: false

  import Phoenix.ConnTest,
    only: [build_conn: 0, post: 2, recycle: 1, json_response: 2, response: 2]

  @endpoint RefmdWeb.Endpoint

  test "signing out everywhere ends sessions and refuses earlier socket tokens" do
    user = Refmd.AccountsFixtures.bound_user_fixture(:crypto.strong_rand_bytes(16))

    # Requests of one browser session.
    data =
      build_conn()
      |> Plug.Test.init_test_session(%{})
      |> RefmdWeb.Session.sign_in(user)
      |> Plug.Conn.get_session()

    session = fn -> Plug.Test.init_test_session(build_conn(), data) end

    %{"token" => token} = session.() |> post("/api/socket-token") |> json_response(200)
    assert {:ok, _} = connect(RefmdWeb.UserSocket, %{}, connect_info: %{auth_token: token})

    # Tokens are compared at millisecond precision.
    Process.sleep(5)
    @endpoint.subscribe("user_socket:" <> user.id)
    assert session.() |> post("/api/sign-out-everywhere") |> response(204)
    assert_receive %Phoenix.Socket.Broadcast{event: "disconnect"}

    assert :error = connect(RefmdWeb.UserSocket, %{}, connect_info: %{auth_token: token})
    assert session.() |> post("/api/socket-token") |> json_response(401)

    # A new sign-in works again.
    fresh = build_conn() |> Plug.Test.init_test_session(%{}) |> RefmdWeb.Session.sign_in(user)
    %{"token" => new_token} = fresh |> post("/api/socket-token") |> json_response(200)
    assert {:ok, _} = connect(RefmdWeb.UserSocket, %{}, connect_info: %{auth_token: new_token})
  end
end
