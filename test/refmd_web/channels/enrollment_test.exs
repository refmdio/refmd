defmodule RefmdWeb.EnrollmentTest do
  @moduledoc """
  Requests to join an account (`docs/sync.md`, section 11.2): they reach the
  account's connected devices at once, are delivered to devices that join
  later, are withdrawn when they expire, and are limited per account.
  """

  use RefmdWeb.ChannelCase, async: false

  alias Refmd.Sync.Scopes
  alias RefmdWeb.{SocketToken, UserSocket}

  setup do
    scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()
    owner = Base.decode64!(scenario["owner"])
    [creation | _] = scenario["steps"]

    assert {:ok, _} =
             Scopes.submit(:account, owner, Base.decode64!(creation["submission"]), owner)

    enrollments = scenario["enrollments"]
    Application.put_env(:refmd, :clock, enrollments["created"])
    :ets.delete_all_objects(Refmd.RateLimit)

    on_exit(fn ->
      Application.delete_env(:refmd, :clock)
      Application.delete_env(:refmd, :enrollment_lifetime_ms)
    end)

    %{
      owner: owner,
      requests: Enum.map(enrollments["requests"], &Base.decode64!/1),
      stale: Base.decode64!(enrollments["stale"])
    }
  end

  defp id64(id), do: Base.url_encode64(id, padding: false)

  defp join!(account, params) do
    user =
      case Refmd.Accounts.get_user_by_account(account) do
        {:ok, user} -> user
        _ -> Refmd.AccountsFixtures.bound_user_fixture(account)
      end

    {:ok, socket} = connect(UserSocket, %{}, connect_info: %{auth_token: SocketToken.issue(user)})
    {:ok, _, channel} = subscribe_and_join(socket, "account:" <> id64(account), params)
    channel
  end

  defp types(<<length::32, body::binary-size(length), _caught_up::8>>), do: types(body, [])
  defp types(<<>>, acc), do: Enum.reverse(acc)

  defp types(
         <<_position::64, _stored::64, type::16, size::32, _::binary-size(size), rest::binary>>,
         acc
       ),
       do: types(rest, [type | acc])

  # Waits for a batch of objects that contains an enrollment request.
  defp assert_request_pushed(timeout) do
    assert_push "objects", {:binary, batch}, timeout

    if 3 in types(batch), do: :ok, else: assert_request_pushed(timeout)
  end

  test "a stored request reaches the connected devices at once, and later ones on join", %{
    owner: owner,
    requests: [request | _]
  } do
    existing = join!(owner, %{"after" => 0, "full" => true})
    assert_push "objects", {:binary, _caught_up}
    new_device = join!(owner, %{"after" => 0, "full" => false})

    started = System.monotonic_time(:millisecond)
    ref = push(new_device, "submit", {:binary, request})
    assert_reply ref, :ok, %{positions: [_]}

    # Pushed without any request from the existing device, within a second.
    assert_request_pushed(1_000)
    assert System.monotonic_time(:millisecond) - started < 1_000

    # A device that joins while the request is open receives it.
    Process.unlink(existing.channel_pid)
    leave(existing)
    _later = join!(owner, %{"after" => 0, "full" => true})
    assert_request_pushed(1_000)
  end

  test "a request after another one reaches the connected devices at once", %{
    owner: owner,
    requests: [first, second | _]
  } do
    # A new device asks, gives up, and another one asks: the second request
    # is pushed like the first, without the existing device doing anything.
    existing = join!(owner, %{"after" => 0, "full" => true})
    assert_push "objects", {:binary, _caught_up}

    for request <- [first, second] do
      new_device = join!(owner, %{"after" => 0, "full" => false})
      started = System.monotonic_time(:millisecond)
      ref = push(new_device, "submit", {:binary, request})
      assert_reply ref, :ok, %{positions: [_]}
      assert_request_pushed(1_000)
      assert System.monotonic_time(:millisecond) - started < 1_000
      Process.unlink(new_device.channel_pid)
      leave(new_device)
    end

    assert Process.alive?(existing.channel_pid)
  end

  test "an expired request is withdrawn from every device", %{
    owner: owner,
    requests: [request | _]
  } do
    Application.put_env(:refmd, :enrollment_lifetime_ms, 100)
    existing = join!(owner, %{"after" => 0, "full" => true})
    ref = push(existing, "submit", {:binary, request})
    assert_reply ref, :ok, %{positions: [_]}
    assert_push "enrollment_expired", %{request: hash}, 2_000
    assert {:ok, <<_::384>>} = Base.url_decode64(hash, padding: false)
  end

  test "requests are refused when made long before, or too many for the account", %{
    owner: owner,
    requests: requests,
    stale: stale
  } do
    channel = join!(owner, %{"after" => 0})
    ref = push(channel, "submit", {:binary, stale})
    assert_reply ref, :error, %{reason: "invalid", index: 0}

    {allowed, refused} = Enum.split(requests, 5)

    for request <- allowed do
      ref = push(channel, "submit", {:binary, request})
      assert_reply ref, :ok, %{positions: [_]}
    end

    ref = push(channel, "submit", {:binary, hd(refused)})
    assert_reply ref, :error, %{reason: "rate_limited", index: 0}
  end

  test "each device learns how many full devices of the account are connected", %{owner: owner} do
    waiting = join!(owner, %{"after" => 0, "full" => false})
    assert_push "devices_online", %{full: 0}
    full = join!(owner, %{"after" => 0, "full" => true})
    assert_push "devices_online", %{full: 1}
    Process.unlink(full.channel_pid)
    leave(full)
    assert_push "devices_online", %{full: 0}, 1_000
    _ = waiting
  end
end
