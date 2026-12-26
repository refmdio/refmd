defmodule Refmd.Federation.ServerKeyStoreTest do
  use RefmdWeb.ConnCase, async: false

  import Ecto.Query

  alias Refmd.Federation.ServerKeyStore

  setup do
    prev_fed = Application.get_env(:refmd, Refmd.Federation)
    ServerKeyStore.clear_cache()

    on_exit(fn ->
      Application.put_env(:refmd, Refmd.Federation, prev_fed || [])
      ServerKeyStore.clear_cache()
    end)

    :ok
  end

  test "proactively rotates local active key within 24h of expiry and returns 404 when disabled" do
    Application.put_env(:refmd, Refmd.Federation, enabled: true, server_name: "alpha.test")
    assert {:ok, key1} = ServerKeyStore.local_active_key()
    soon = DateTime.add(DateTime.utc_now(), 3600, :second)

    from(k in "server_signing_keys", where: k.key_id == ^key1.key_id)
    |> Refmd.Repo.update_all(set: [valid_until: soon])

    ServerKeyStore.clear_cache()
    assert {:ok, key2} = ServerKeyStore.local_active_key()
    assert key2.key_id != key1.key_id
    assert {:ok, _doc} = ServerKeyStore.local_key_document()

    Application.put_env(:refmd, Refmd.Federation, enabled: false, server_name: "alpha.test")
    assert build_conn() |> get("/_refmd/key/v1/server") |> json_response(404)
  end
end
