defmodule RefmdWeb.GuestTest do
  use RefmdWeb.ChannelCase, async: false

  import Phoenix.ConnTest, only: [build_conn: 0, post: 3, json_response: 2]

  import Ecto.Query, only: [from: 2]

  alias Refmd.Sync.Scopes

  setup do
    scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()
    owner = Base.decode64!(scenario["owner"])

    # Accounts, the workspace, a member, a document with its first batch, and
    # the share link with its link keys.
    for index <- [0, 1, 2, 3, 4, 5, 9] do
      step = Enum.at(scenario["steps"], index)
      kind = String.to_existing_atom(step["scope"])
      id = Base.decode64!(step["id"])
      principal = if kind == :account, do: id, else: owner
      assert {:ok, _} = Scopes.submit(kind, id, Base.decode64!(step["submission"]), principal)
    end

    url = fn key -> scenario[key] |> Base.decode64!() |> Base.url_encode64(padding: false) end

    # Renewals and requests in the scenario are signed at the time of its
    # requests, which serves as the server's clock.
    Application.put_env(:refmd, :clock, scenario["requests"]["created"])
    on_exit(fn -> Application.delete_env(:refmd, :clock) end)

    %{
      params: %{
        "workspace" => url.("workspace"),
        "link" => url.("link"),
        "access_token" => url.("access_token"),
        "certificate" => url.("guest_certificate")
      },
      renewal: url.("guest_renewal"),
      resource64: url.("resource")
    }
  end

  defp scenario_owner do
    ("test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!())["owner"]
  end

  defp types(<<length::32, body::binary-size(length), _caught_up::8>>), do: types(body, [])
  defp types(<<>>, acc), do: Enum.reverse(acc)

  defp types(
         <<_position::64, _stored::64, type::16, size::32, _::binary-size(size), rest::binary>>,
         acc
       ),
       do: types(rest, [type | acc])

  test "guests register within the link's limit and receive what the link covers", %{
    params: params,
    renewal: renewal,
    resource64: resource64
  } do
    wrong = %{
      params
      | "access_token" => Base.url_encode64(:binary.copy(<<0>>, 32), padding: false)
    }

    assert %{"error" => "not_found"} =
             build_conn() |> post("/api/guests", wrong) |> json_response(404)

    # The link's level and expiry, which the certificate states, are shown
    # to holders of its access token.
    link_params = Map.take(params, ["workspace", "link", "access_token"])

    assert %{"level" => level, "expires" => _} =
             build_conn() |> post("/api/guests/link", link_params) |> json_response(200)

    assert level in ["view", "comment", "edit"]

    assert %{"error" => "not_found"} =
             build_conn()
             |> post("/api/guests/link", Map.take(wrong, ["workspace", "link", "access_token"]))
             |> json_response(404)

    body = build_conn() |> post("/api/guests", params) |> json_response(200)
    assert %{"token" => token, "certificate" => certificate} = body

    # The same guest registers again for a new token without taking another
    # place, with a renewal signed by its key; the certificate alone, which
    # others can see, or a token it was given before, is not enough.
    assert %{"error" => "registered"} =
             build_conn() |> post("/api/guests", params) |> json_response(403)

    assert %{"error" => "registered"} =
             build_conn()
             |> post("/api/guests", Map.put(params, "previous_token", token))
             |> json_response(403)

    assert %{"token" => _, "certificate" => ^certificate} =
             build_conn()
             |> post("/api/guests", Map.put(params, "renewal", renewal))
             |> json_response(200)

    # Each renewal is accepted once, and only near the time it was signed.
    assert %{"error" => "registered"} =
             build_conn()
             |> post("/api/guests", Map.put(params, "renewal", renewal))
             |> json_response(403)

    created = Application.get_env(:refmd, :clock)
    Application.put_env(:refmd, :clock, created + 6 * 60 * 1000)

    assert %{"error" => "registered"} =
             build_conn()
             |> post("/api/guests", Map.put(params, "renewal", renewal))
             |> json_response(403)

    Application.put_env(:refmd, :clock, created)

    assert [_] = Refmd.Repo.all(from(g in "guests", select: g.certificate))

    {:ok, socket} = connect(RefmdWeb.GuestSocket, %{}, connect_info: %{auth_token: token})
    topic = "link:" <> params["workspace"] <> ":" <> params["link"]
    {:ok, _, channel} = subscribe_and_join(socket, topic, %{})

    assert_receive %Phoenix.Socket.Message{
      topic: ^topic,
      event: "objects",
      payload: {:binary, batch}
    }

    received = types(batch)

    # Guests read the account logs of the workspace's principals.
    owner = Base.decode64!(scenario_owner())
    ref = push(channel, "account_records", {:binary, owner <> <<0::64>>})
    assert_reply ref, :ok, {:binary, _records}

    # Guests cannot store certificates or keys over the channel; only
    # registration stores certificates.
    certificate = Refmd.Sync.Codec.encode_submission([{22, "x"}, {19, "y"}])
    ref = push(channel, "submit", {:binary, certificate})
    assert_reply ref, :error, %{reason: "forbidden", index: 0}
    keys = Refmd.Sync.Codec.encode_submission([{25, "x"}, {19, "y"}])
    ref = push(channel, "submit", {:binary, keys})
    assert_reply ref, :error, %{reason: "forbidden", index: 1}

    # Entries, the excerpt of the resource key batch, the update batch, the
    # link keys, and the guest's certificate; not the member's key delivery.
    assert Enum.sort(Enum.uniq(received)) == [16, 20, 21, 22, 25]
    refute 17 in received

    assert {:error, %{reason: "forbidden"}} =
             subscribe_and_join(
               socket,
               "link:" <> params["workspace"] <> ":" <> params["workspace"],
               %{}
             )

    # Presence on the shared resource, and only there.
    resource = "resource:" <> params["workspace"] <> ":"
    assert {:ok, _, _} = subscribe_and_join(socket, resource <> resource64, %{})

    assert {:error, %{reason: "forbidden"}} =
             subscribe_and_join(socket, resource <> params["link"], %{})
  end

  test "links refuse guests after their expiry", %{params: params} do
    link_params = Map.take(params, ["workspace", "link", "access_token"])

    assert %{"expires" => expires} =
             build_conn() |> post("/api/guests/link", link_params) |> json_response(200)

    assert is_integer(expires)
    Application.put_env(:refmd, :clock, expires)
    on_exit(fn -> Application.delete_env(:refmd, :clock) end)

    assert %{"error" => "expired"} =
             build_conn() |> post("/api/guests/link", link_params) |> json_response(403)

    assert %{"error" => "expired"} =
             build_conn() |> post("/api/guests", params) |> json_response(403)
  end

  test "members receive guest certificates but not what is addressed to guests" do
    account = :crypto.strong_rand_bytes(16)
    guest = :crypto.strong_rand_bytes(48)

    object = fn type, recipient_guest, recipient_account ->
      %{object_type: type, recipient_guest: recipient_guest, recipient_account: recipient_account}
    end

    assert RefmdWeb.WorkspaceChannel.visible?(object.(22, guest, nil), account)
    refute RefmdWeb.WorkspaceChannel.visible?(object.(24, guest, nil), account)
    assert RefmdWeb.WorkspaceChannel.visible?(object.(25, nil, nil), account)
    assert RefmdWeb.WorkspaceChannel.visible?(object.(17, nil, account), account)
    refute RefmdWeb.WorkspaceChannel.visible?(object.(17, nil, guest), account)
  end

  test "guest sockets need a valid token" do
    assert :error = connect(RefmdWeb.GuestSocket, %{}, connect_info: %{auth_token: "forged"})
  end
end
