defmodule Refmd.Accounts.PasswordTest do
  use Refmd.DataCase, async: false

  alias Refmd.Accounts.Password
  alias Refmd.AccountsFixtures

  test "validates password length, confirmation, current password, and removal" do
    user = AccountsFixtures.user_fixture()

    refute Password.has_password?(user)
    assert {:error, :password_too_short} = Password.change(user, "short", "short", nil, nil)

    assert {:error, :password_mismatch} =
             Password.change(user, "valid-password-123", "different-1234", nil, nil)

    assert {:ok, with_pw} =
             Password.change(user, "valid-password-123", "valid-password-123", nil, nil)

    assert Password.has_password?(with_pw)

    assert {:error, :current_password_invalid} =
             Password.change(
               with_pw,
               "new-password-1234",
               "new-password-1234",
               "wrong-pass",
               nil
             )

    assert {:ok, without_pw} = Password.remove(with_pw)
    refute Password.has_password?(without_pw)
  end

  test "handles invalid sign_in/valid? inputs, disabled password method, and invalid reset codes" do
    prev = Application.get_env(:refmd, Refmd.Accounts)
    on_exit(fn -> Application.put_env(:refmd, Refmd.Accounts, prev) end)

    user = AccountsFixtures.user_fixture()

    assert :error = Password.sign_in(nil, nil)
    refute Password.valid?(nil, nil)

    assert {:error, :invalid_code} =
             Password.reset_with_code(
               to_string(user.email),
               "00000000",
               "brand-new-strong-password",
               "brand-new-strong-password"
             )

    Application.put_env(:refmd, Refmd.Accounts, login_methods: [:email_code], registration: :open)

    assert {:error, :forbidden} =
             Password.register(
               "disabled@example.com",
               "long-enough-password",
               "long-enough-password"
             )

    assert {:error, :forbidden} =
             Password.request_reset_code(to_string(user.email), reveal_rate_limit: true)

    assert :ok = Password.request_reset_code(to_string(user.email), reveal_rate_limit: false)

    assert {:error, :forbidden} =
             Password.reset_with_code(
               to_string(user.email),
               "00000000",
               "brand-new-strong-password",
               "brand-new-strong-password"
             )
  end
end
