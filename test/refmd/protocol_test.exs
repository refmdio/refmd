defmodule Refmd.ProtocolTest do
  use ExUnit.Case, async: true
  use ExUnitProperties

  alias Refmd.Protocol

  test "rejects submissions that fail to decode" do
    view = Protocol.account_view_new(:crypto.strong_rand_bytes(16))
    assert Protocol.account_view_apply(view, <<0, 1, 2>>) == {:error, {:invalid, 0, nil}}

    assert {:error, {:invalid, 0, nil}} =
             Protocol.federated_workspace_view_create(<<1, 2, 3>>, [view])
  end

  test "rejects identifiers of the wrong size" do
    assert_raise ArgumentError, fn -> Protocol.account_view_new(<<1, 2, 3>>) end
  end

  property "rejects arbitrary truncated or corrupted wire inputs without crashing BEAM" do
    ws_id = <<1::128>>

    # Every valid signed protocol object carries an ML-DSA-87 signature (4,627 bytes),
    # so any binary <= 256 bytes is guaranteed malformed and must deterministically
    # return {:error, _}.
    check all(bin <- binary(max_length: 256)) do
      acct_view = Protocol.account_view_new(ws_id)

      assert {:error, _} = Protocol.account_view_apply(acct_view, bin)
      assert {:error, _} = Protocol.federated_workspace_view_create(bin, [])

      assert {:error, _} =
               Protocol.server_key_document_verify(bin, "a.test", 1_700_000_000_000, nil)

      assert {:error, _} = Protocol.attachment_manifest_check(bin, [])
      assert {:error, _} = Protocol.attachment_manifest_v2_check(bin, [])
      assert {:error, _} = Protocol.authorization_entry_v1_info(bin)
      assert {:error, _} = Protocol.authorization_entry_v2_info(bin)
      assert {:error, _} = Protocol.federated_invite_verify(bin, acct_view, 1_700_000_000_000)
    end
  end
end
