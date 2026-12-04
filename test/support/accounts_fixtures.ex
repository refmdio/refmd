defmodule Refmd.AccountsFixtures do
  @moduledoc "Users for tests."

  alias Refmd.Accounts

  @doc "A user without a password, with a unique email address."
  def user_fixture(email \\ nil) do
    email = email || "user#{System.unique_integer([:positive])}@example.com"
    {:ok, user} = Accounts.register_without_password(email, authorize?: false)
    user
  end

  @doc "A user bound to the protocol account `account`."
  def bound_user_fixture(account) do
    {:ok, user} = Accounts.bind_account(user_fixture(), account)
    user
  end
end
