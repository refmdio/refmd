defmodule Refmd.ProtocolFederationTest do
  use ExUnit.Case, async: true

  alias Refmd.Protocol

  test "validates and canonicalizes federated handles and server names" do
    assert {:ok, "alice.1", "refmd.io"} = Protocol.validate_federated_handle("@Alice.1:RefMD.io")
    assert {:error, :invalid} = Protocol.validate_federated_handle("@admin:refmd.io")
    assert {:error, :invalid} = Protocol.validate_federated_handle("@AAAAAAAAAAAAAAAAAAAAAA")
    assert Protocol.validate_server_name("refmd.io")
    assert Protocol.validate_server_name("app.refmd.io:443")
    refute Protocol.validate_server_name("127.0.0.1")
    refute Protocol.validate_server_name("RefMD.io")
    refute Protocol.validate_server_name("localhost")
  end

  test "signs and verifies S2S requests and TOFU server key rotations" do
    assert {:ok, seed1, pk1} = Protocol.s2s_generate_signing_key()
    assert {:ok, seed2, pk2} = Protocol.s2s_generate_signing_key()

    now = 1_700_000_000_000
    valid_until = now + 86_400_000

    assert {:ok, doc1} =
             Protocol.server_key_document_sign(
               seed1,
               "refmd.io",
               "mldsa87:1",
               valid_until,
               [],
               []
             )

    assert {:ok, %{server_name: "refmd.io", verify_keys: [{"mldsa87:1", ^pk1}]}} =
             Protocol.server_key_document_verify(doc1, "refmd.io", now, nil)

    # Unattested rotation from pinned key1 -> key2 fails TOFU
    assert {:ok, doc2_unattested} =
             Protocol.server_key_document_sign(
               seed2,
               "refmd.io",
               "mldsa87:2",
               valid_until,
               [],
               []
             )

    assert {:error, :invalid} =
             Protocol.server_key_document_verify(
               doc2_unattested,
               "refmd.io",
               now,
               {"mldsa87:1", pk1}
             )

    # Attested rotation with previous seed succeeds TOFU
    assert {:ok, doc2_attested} =
             Protocol.server_key_document_sign(
               seed2,
               "refmd.io",
               "mldsa87:2",
               valid_until,
               [{"mldsa87:1", pk1, now}],
               [{"mldsa87:1", seed1}]
             )

    assert {:ok, %{server_name: "refmd.io", verify_keys: [{"mldsa87:2", ^pk2}]}} =
             Protocol.server_key_document_verify(
               doc2_attested,
               "refmd.io",
               now,
               {"mldsa87:1", pk1}
             )

    # S2S HTTP request sign/verify + destination binding
    nonce = :crypto.strong_rand_bytes(16)

    assert {:ok, sig} =
             Protocol.s2s_sign_request(
               seed2,
               "mldsa87:2",
               "refmd.io",
               "peer.example",
               "PUT",
               "/_refmd/federation/v1/transactions/tx1",
               now,
               nonce,
               "payload"
             )

    assert :ok =
             Protocol.s2s_verify_request(
               pk2,
               "mldsa87:2",
               "refmd.io",
               "peer.example",
               "PUT",
               "/_refmd/federation/v1/transactions/tx1",
               now,
               nonce,
               "payload",
               sig
             )

    # Forwarding to another destination MUST fail
    assert {:error, :invalid} =
             Protocol.s2s_verify_request(
               pk2,
               "mldsa87:2",
               "refmd.io",
               "victim.example",
               "PUT",
               "/_refmd/federation/v1/transactions/tx1",
               now,
               nonce,
               "payload",
               sig
             )

    # Oversized untrusted inputs MUST return {:error, :invalid} without panicking
    assert {:error, :invalid} =
             Protocol.s2s_verify_request(
               pk2,
               String.duplicate("k", 256),
               "refmd.io",
               "peer.example",
               String.duplicate("P", 40),
               "/_refmd/federation/v1/transactions/tx1",
               now,
               nonce,
               "payload",
               sig
             )
  end
end
