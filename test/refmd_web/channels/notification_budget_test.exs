defmodule RefmdWeb.NotificationBudgetTest do
  use ExUnit.Case, async: true

  alias RefmdWeb.ScopeStream

  @notification 30
  @comment 26

  test "a sender's notifications to a workspace are limited, and other objects are not" do
    workspace = :crypto.strong_rand_bytes(16)
    sender = "member-#{System.unique_integer([:positive])}"
    notifications = List.duplicate({@notification, <<>>}, 150)

    assert ScopeStream.notification_budget(sender, workspace, [{@comment, <<>>}]) == :ok
    assert ScopeStream.notification_budget(sender, workspace, notifications) == :ok

    # 300 in one minute exceed 200: refused at the first notification.
    assert ScopeStream.notification_budget(sender, workspace, [{@comment, <<>>} | notifications]) ==
             {:rate_limited, 1}

    # Other senders and other workspaces have their own budgets.
    assert ScopeStream.notification_budget(sender <> "-other", workspace, notifications) == :ok

    assert ScopeStream.notification_budget(sender, :crypto.strong_rand_bytes(16), notifications) ==
             :ok
  end
end
