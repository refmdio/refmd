defmodule Refmd.Accounts.SecurityNoticeTest do
  use Refmd.DataCase, async: false
  use Oban.Testing, repo: Refmd.Repo

  import Swoosh.TestAssertions

  alias Refmd.Accounts.SecurityNotice
  alias Refmd.Sync.Scopes

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})

    for {_, pid, _, _} <- DynamicSupervisor.which_children(Refmd.Sync.ScopeSupervisor) do
      DynamicSupervisor.terminate_child(Refmd.Sync.ScopeSupervisor, pid)
    end

    :ok
  end

  test "users are emailed when a device is added after the account exists" do
    scenario = "test/fixtures/sync_scenario.json" |> File.read!() |> Jason.decode!()
    owner = Base.decode64!(scenario["owner"])
    user = Refmd.AccountsFixtures.bound_user_fixture(owner)
    creation = Enum.at(scenario["steps"], 0)
    later_device = List.last(scenario["steps"])

    # Creating the account adds its first device without a notice.
    assert {:ok, _} =
             Scopes.submit(:account, owner, Base.decode64!(creation["submission"]), owner)

    refute_enqueued(worker: SecurityNotice)

    assert {:ok, _} =
             Scopes.submit(:account, owner, Base.decode64!(later_device["submission"]), owner)

    account = Base.url_encode64(owner, padding: false)

    assert_enqueued(
      worker: SecurityNotice,
      args: %{"account" => account, "kinds" => ["device_certificate"]}
    )

    assert :ok =
             perform_job(SecurityNotice, %{
               "account" => account,
               "kinds" => ["device_certificate"]
             })

    assert_email_sent(fn email ->
      assert email.to == [{"", to_string(user.email)}]
      assert email.text_body =~ "A device was added"
    end)
  end
end
