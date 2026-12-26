defmodule Refmd.OAuth.ClientStoreTest do
  use ExUnit.Case, async: true

  alias Refmd.OAuth.ClientStore

  test "returns metadata and enforces public native DPoP client properties" do
    assert ClientStore.consent_name("refmd-desktop") == "RefMD for desktop"
    assert ClientStore.consent_name("refmd-cli") == "the RefMD command line"
    assert ClientStore.consent_name("other-client") == "other-client"
    assert ClientStore.consent_name(nil) == ""

    assert {:ok, client} = ClientStore.load_client("refmd-desktop")
    assert {:error, :not_found} = ClientStore.load_client("unknown")

    refute ClientStore.verify_client_secret(client, "anything")
    refute ClientStore.verify_dummy_client_secret("anything")
    assert ClientStore.client_id(client) == "refmd-desktop"
    assert ClientStore.client_jwks(client) == nil
    assert ClientStore.client_auth_method(client) == "none"
    assert ClientStore.client_mtls_metadata(client) == nil
    assert length(ClientStore.client_redirect_uris(client)) == 2
    assert ClientStore.client_public?(client)
    assert ClientStore.client_native?(client)
    refute ClientStore.client_requires_mtls?(client)
    assert ClientStore.client_requires_dpop?(client)
    assert ClientStore.client_grant_types(client) == ["authorization_code", "refresh_token"]
  end
end
