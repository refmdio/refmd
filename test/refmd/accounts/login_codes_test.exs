defmodule Refmd.Accounts.LoginCodesTest do
  use Refmd.DataCase, async: false

  alias Refmd.Accounts.LoginCodes
  alias Refmd.AccountsFixtures

  test "allows valid code on 5th attempt after 4 wrong guesses and locks out after 5 wrong guesses" do
    user = AccountsFixtures.user_fixture()
    email = to_string(user.email)

    # Case 1: 4 wrong attempts (limit - 1), then 5th attempt (exact @max_attempts = 5) with valid code succeeds
    {:ok, code1} = LoginCodes.issue(email, :operator)
    wrong1 = if code1 == "00000000", do: "11111111", else: "00000000"

    for _ <- 1..4 do
      assert :error == LoginCodes.verify(email, wrong1)
    end

    assert {:ok, verified_user} = LoginCodes.verify(email, code1)
    assert verified_user.id == user.id

    # Consumed code cannot be reused
    assert :error == LoginCodes.verify(email, code1)

    # Case 2: 5 wrong attempts exhaust @max_attempts = 5; 6th attempt even with valid code fails
    {:ok, code2} = LoginCodes.issue(email, :operator)
    wrong2 = if code2 == "00000000", do: "11111111", else: "00000000"

    for _ <- 1..5 do
      assert :error == LoginCodes.verify(email, wrong2)
    end

    assert :error == LoginCodes.verify(email, code2)
  end

  test "isolates purpose-specific codes and rejects unknown operator emails or non-binary inputs" do
    user = AccountsFixtures.user_fixture()
    email = to_string(user.email)

    assert {:error, :no_user} = LoginCodes.issue_for_operator("nobody@example.com")
    assert {:ok, op_code} = LoginCodes.issue_for_operator(email)
    assert :error == LoginCodes.verify_purpose(email, op_code, :delete_account)
    assert {:ok, _} = LoginCodes.verify(email, op_code)

    {:ok, del_code} = LoginCodes.issue(email, :delete_account)
    assert :error == LoginCodes.verify(email, del_code)
    assert :ok == LoginCodes.verify_purpose(email, del_code, :delete_account)
    assert :error == LoginCodes.verify_purpose(email, del_code, :delete_account)

    assert :error == LoginCodes.verify(nil, "12345678")
    assert :error == LoginCodes.verify_purpose(email, nil, :delete_account)
  end
end
