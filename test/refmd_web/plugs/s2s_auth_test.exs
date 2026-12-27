defmodule RefmdWeb.Plugs.S2sAuthTest do
  use RefmdWeb.ConnCase, async: false

  alias Refmd.Federation.{Config, ServerKeyStore}
  alias Refmd.Protocol
  alias RefmdWeb.Plugs.S2sAuth

  setup do
    Ecto.Adapters.SQL.Sandbox.mode(Refmd.Repo, {:shared, self()})

    prev_fed = Application.get_env(:refmd, Refmd.Federation)

    Application.put_env(:refmd, Refmd.Federation,
      enabled: true,
      server_name: "alpha.test",
      allowlist: [],
      denylist: [],
      allow_loopback: true
    )

    ServerKeyStore.clear_cache()
    S2sAuth.clear_nonces()

    {:ok, seed, pk} = Protocol.s2s_generate_signing_key()
    key_id = "ml-dsa-87:s2s1"
    valid_until = Refmd.Clock.now_ms() + 86_400_000
    {:ok, doc} = Protocol.server_key_document_sign(seed, "beta.test", key_id, valid_until, [], [])
    {:ok, _} = ServerKeyStore.ingest_remote_document("beta.test", doc)

    on_exit(fn ->
      Application.put_env(:refmd, Refmd.Federation, prev_fed || [])
      ServerKeyStore.clear_cache()
      S2sAuth.clear_nonces()
    end)

    %{peer: %{server: "beta.test", key_id: key_id, seed: seed, pk: pk}}
  end

  defp signed_plug_conn(method, path, raw_body, peer, opts \\ []) do
    ts = Keyword.get(opts, :ts, Refmd.Clock.now_ms())
    nonce = Keyword.get(opts, :nonce, :crypto.strong_rand_bytes(16))
    origin = Keyword.get(opts, :origin, peer.server)
    destination = Keyword.get(opts, :destination, Config.server_name())
    content_type = Keyword.get(opts, :content_type, "application/json")
    capture_raw? = Keyword.get(opts, :capture_raw, true)

    {:ok, sig} =
      Protocol.s2s_sign_request(
        peer.seed,
        peer.key_id,
        origin,
        destination,
        String.upcase(to_string(method)),
        path,
        ts,
        nonce,
        raw_body
      )

    sig = Keyword.get(opts, :override_sig, sig)

    header =
      Keyword.get(
        opts,
        :override_header,
        ~s(Refmd-S2S origin="#{origin}",key_id="#{peer.key_id}",ts="#{ts}",nonce="#{Base.url_encode64(nonce, padding: false)}",sig="#{Base.url_encode64(sig, padding: false)}")
      )

    Plug.Test.conn(method, path, raw_body)
    |> put_req_header("authorization", header)
    |> then(fn c ->
      if content_type, do: put_req_header(c, "content-type", content_type), else: c
    end)
    |> then(fn c ->
      if capture_raw?, do: Plug.Conn.put_private(c, :refmd_raw_body, raw_body), else: c
    end)
  end

  test "enforces exact ±300_000 ms skew on regular S2S routes and ±60_000 ms on presence", %{
    peer: peer
  } do
    reg_path = "/_refmd/federation/v1/accounts/resolve?handle=@a:alpha.test"
    pres_path = "/_refmd/federation/v1/presence"

    for {delta, expected_halted} <- [
          {299_000, false},
          {-299_000, false},
          {301_000, true},
          {-300_001, true}
        ] do
      ts = Refmd.Clock.now_ms() + delta

      conn =
        signed_plug_conn(:get, reg_path, "", peer, ts: ts, content_type: nil)
        |> S2sAuth.call([])

      assert conn.halted == expected_halted

      if expected_halted do
        assert conn.status == 401
      else
        assert conn.assigns.s2s_origin == "beta.test"
      end
    end

    for {delta, expected_halted} <- [
          {59_000, false},
          {-59_000, false},
          {61_000, true},
          {-60_001, true}
        ] do
      ts = Refmd.Clock.now_ms() + delta

      conn =
        signed_plug_conn(:put, pres_path, "{}", peer, ts: ts)
        |> S2sAuth.call([])

      assert conn.halted == expected_halted

      if expected_halted do
        assert conn.status == 401
      else
        assert conn.assigns.s2s_origin == "beta.test"
      end
    end
  end

  test "detects replayed nonces on both regular and presence endpoints", %{peer: peer} do
    nonce = :crypto.strong_rand_bytes(16)
    reg_path = "/_refmd/federation/v1/accounts/resolve?handle=@a:alpha.test"

    c1 =
      signed_plug_conn(:get, reg_path, "", peer, nonce: nonce, content_type: nil)
      |> S2sAuth.call([])

    refute c1.halted

    c2 =
      signed_plug_conn(:get, reg_path, "", peer, nonce: nonce, content_type: nil)
      |> S2sAuth.call([])

    assert c2.halted
    assert c2.status == 401
    assert JSON.decode!(c2.resp_body) == %{"error" => "replayed"}

    pres_nonce = :crypto.strong_rand_bytes(16)
    pres_path = "/_refmd/federation/v1/presence"

    p1 = signed_plug_conn(:put, pres_path, "{}", peer, nonce: pres_nonce) |> S2sAuth.call([])
    refute p1.halted

    p2 = signed_plug_conn(:put, pres_path, "{}", peer, nonce: pres_nonce) |> S2sAuth.call([])
    assert p2.halted
    assert p2.status == 401
    assert JSON.decode!(p2.resp_body) == %{"error" => "replayed"}
  end

  test "rejects disabled federation, bad media types, _method override, missing raw body, malformed headers, and bad signatures",
       %{peer: peer} do
    path = "/_refmd/federation/v1/transactions/tx1"

    c_ct =
      signed_plug_conn(:put, path, "{}", peer, content_type: "application/x-www-form-urlencoded")
      |> S2sAuth.call([])

    assert c_ct.status == 415

    c_method =
      signed_plug_conn(:put, path, "{}", peer)
      |> Map.put(:params, %{"_method" => "DELETE"})
      |> S2sAuth.call([])

    assert c_method.status == 415

    c_raw =
      signed_plug_conn(:put, path, "{}", peer, capture_raw: false)
      |> put_req_header("content-length", "2")
      |> S2sAuth.call([])

    assert c_raw.status == 415

    c_get_body =
      signed_plug_conn(:get, "/_refmd/federation/v1/accounts/resolve", "", peer,
        content_type: nil
      )
      |> put_req_header("transfer-encoding", "chunked")
      |> S2sAuth.call([])

    assert c_get_body.status == 415

    for bad_header <- [
          "Bearer something",
          ~s(Refmd-S2S origin="beta.test",origin="beta.test",key_id="k",ts="1",nonce="a",sig="b"),
          ~s(Refmd-S2S origin="BETA.TEST",key_id="k",ts="1",nonce="AAAAAAAAAAAAAAAAAAAAAA",sig="YQ"),
          ~s(Refmd-S2S malformed)
        ] do
      c =
        signed_plug_conn(:put, path, "{}", peer, override_header: bad_header)
        |> S2sAuth.call([])

      assert c.status == 401
    end

    c_sig =
      signed_plug_conn(:put, path, "{}", peer, override_sig: :crypto.strong_rand_bytes(64))
      |> S2sAuth.call([])

    assert c_sig.status == 401

    Application.put_env(:refmd, Refmd.Federation, enabled: false, server_name: "alpha.test")
    c_off = signed_plug_conn(:put, path, "{}", peer) |> S2sAuth.call([])
    assert c_off.status == 404
  end
end
