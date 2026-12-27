defmodule Refmd.Federation.BlocklistTest do
  use Refmd.DataCase, async: false

  import Ecto.Query

  alias Refmd.Federation.Blocklist

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})
    :ok
  end

  test "validates server names, reloads ETS cache from database, and handles periodic refresh ticks" do
    assert {:error, _} = Blocklist.block("127.0.0.1", "bad")
    assert {:error, :not_found} = Blocklist.unblock("never-blocked.example")

    {:ok, _} = Blocklist.block("prune-me.example", "test")
    assert "prune-me.example" in Blocklist.servers()

    Refmd.Repo.delete_all(from(e in Blocklist.Entry, where: e.server_name == "prune-me.example"))

    assert :ok = Blocklist.reload()
    refute "prune-me.example" in Blocklist.servers()

    assert {:ok, _} = Blocklist.block("default-reason.example")
    send(Process.whereis(Blocklist), :refresh)
    _ = :sys.get_state(Blocklist)
    assert Process.alive?(Process.whereis(Blocklist))
    assert :ok = Blocklist.unblock("default-reason.example")
  end
end
