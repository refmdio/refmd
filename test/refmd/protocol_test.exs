defmodule Refmd.ProtocolTest do
  use ExUnit.Case, async: true

  test "loads the protocol NIF" do
    assert {:module, Refmd.Protocol} = Code.ensure_loaded(Refmd.Protocol)
  end
end
