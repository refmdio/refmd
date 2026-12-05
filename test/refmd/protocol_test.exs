defmodule Refmd.ProtocolTest do
  use ExUnit.Case, async: true

  alias Refmd.Protocol

  test "lists the object types of the synchronization specification" do
    types = Protocol.object_types()
    assert {1, true} in types
    assert {16, false} in types
    assert length(types) == 24
  end

  test "rejects submissions that fail to decode" do
    view = Protocol.account_view_new(:crypto.strong_rand_bytes(16))
    assert Protocol.account_view_apply(view, <<0, 1, 2>>) == {:error, {:invalid, 0, nil}}
    assert Protocol.account_view_evaluate(view, <<>>) == {:error, {:invalid, 0, nil}}
    assert Protocol.account_view_sequence(view) == nil
    assert {:error, {:invalid, 0, nil}} = Protocol.workspace_view_create(<<1, 2, 3>>, [view])
  end

  test "rejects identifiers of the wrong size" do
    assert_raise ArgumentError, fn -> Protocol.account_view_new(<<1, 2, 3>>) end
  end
end
