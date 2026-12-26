defmodule Refmd.OAuth.PrincipalStoreTest do
  use Refmd.DataCase, async: false

  alias Refmd.{Accounts, AccountsFixtures}
  alias Refmd.OAuth.PrincipalStore

  test "encodes/decodes subjects, builds principals, and enforces disabled/revoked refresh rules" do
    user = AccountsFixtures.user_fixture()
    sub = PrincipalStore.subject(user.id)
    assert sub == "usr_" <> user.id
    assert {:ok, user.id} == PrincipalStore.user_id(sub)
    assert :error == PrincipalStore.user_id("bad_prefix")
    assert [%Attesto.PrincipalKind{sub_prefix: "usr_"}] = PrincipalStore.principal_kinds()

    assert {:ok, loaded} = PrincipalStore.load_principal(sub)
    assert loaded.id == user.id
    assert {:error, :not_found} = PrincipalStore.load_principal("usr_" <> Ecto.UUID.generate())

    assert %{kind: "user", sub: ^sub, scopes: ["read"]} =
             PrincipalStore.build_principal(%{}, sub, ["read"])

    assert {:error, :access_denied} =
             PrincipalStore.build_principal(%{}, "usr_" <> Ecto.UUID.generate(), ["read"])

    # Active user refresh succeeds
    now_sec = System.system_time(:second)

    assert %{kind: "user", sub: ^sub, scopes: ["read"]} =
             PrincipalStore.build_refresh_principal(%{}, %{
               subject: sub,
               scope: ["read"],
               auth_time: now_sec
             })

    # Sign out everywhere revokes refresh for grants issued earlier
    {:ok, _} = Accounts.SignOut.everywhere(user)

    assert {:error, :invalid_grant} =
             PrincipalStore.build_refresh_principal(%{}, %{
               subject: sub,
               scope: ["read"],
               auth_time: now_sec - 10
             })

    # Disabled user cannot refresh
    user2 = AccountsFixtures.user_fixture()
    {:ok, _} = Accounts.disable_user(user2)

    assert {:error, :invalid_grant} =
             PrincipalStore.build_refresh_principal(%{}, %{
               subject: PrincipalStore.subject(user2.id),
               scope: ["read"],
               auth_time: now_sec
             })
  end
end
