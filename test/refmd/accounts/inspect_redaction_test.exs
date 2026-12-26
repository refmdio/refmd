defmodule Refmd.Accounts.InspectRedactionTest do
  use ExUnit.Case, async: true

  alias Refmd.Accounts.{LoginCode, User, UserIdentity}

  test "redacts secrets when inspecting User, UserIdentity, and LoginCode" do
    user = %User{email: "a@example.com", hashed_password: "secret-password-hash"}
    refute inspect(user) =~ "secret-password-hash"

    identity = %UserIdentity{
      strategy: "github",
      uid: "1",
      access_token: "gho_secret",
      refresh_token: "ghr_secret"
    }

    refute inspect(identity) =~ "gho_secret"
    refute inspect(identity) =~ "ghr_secret"

    code = %LoginCode{email: "a@example.com", code_hash: "secret-code-hash"}
    refute inspect(code) =~ "secret-code-hash"
  end
end
