defmodule RefmdWeb.PasskeyControllerTest do
  use RefmdWeb.ConnCase, async: false

  import Refmd.AccountsFixtures

  # An emulated authenticator with a P-256 key, attestation "none".
  defp authenticator do
    {public, private} = :crypto.generate_key(:ecdh, :prime256v1)
    <<4, x::binary-size(32), y::binary-size(32)>> = public
    %{credential_id: :crypto.strong_rand_bytes(16), private: private, x: x, y: y, count: 1}
  end

  defp b64(bytes), do: Base.url_encode64(bytes, padding: false)
  defp bytes(value), do: %CBOR.Tag{tag: :bytes, value: value}
  defp rp_hash, do: :crypto.hash(:sha256, URI.parse(RefmdWeb.Endpoint.url()).host)

  defp client_data(type, challenge) do
    Jason.encode!(%{type: type, challenge: challenge, origin: RefmdWeb.Endpoint.url()})
  end

  defp attestation(key, challenge) do
    cose = CBOR.encode(%{1 => 2, 3 => -7, -1 => 1, -2 => bytes(key.x), -3 => bytes(key.y)})

    auth_data =
      rp_hash() <>
        <<0x45, 0::32>> <>
        <<0::128>> <> <<byte_size(key.credential_id)::16>> <> key.credential_id <> cose

    %{
      "attestationObject" =>
        b64(CBOR.encode(%{"fmt" => "none", "attStmt" => %{}, "authData" => bytes(auth_data)})),
      "clientDataJSON" => b64(client_data("webauthn.create", challenge))
    }
  end

  defp assertion(key, challenge, count) do
    auth_data = rp_hash() <> <<0x05, count::32>>
    client_data = client_data("webauthn.get", challenge)
    message = auth_data <> :crypto.hash(:sha256, client_data)
    signature = :crypto.sign(:ecdsa, :sha256, message, [key.private, :prime256v1])

    %{
      "id" => b64(key.credential_id),
      "response" => %{
        "authenticatorData" => b64(auth_data),
        "clientDataJSON" => b64(client_data),
        "signature" => b64(signature)
      }
    }
  end

  defp signed_in(user) do
    build_conn()
    |> Phoenix.ConnTest.init_test_session(%{})
    |> RefmdWeb.Session.sign_in(user)
  end

  test "registers a passkey and signs in with it" do
    user = user_fixture()
    key = authenticator()

    conn = signed_in(user) |> post(~p"/account/passkeys/options")
    %{"publicKey" => options} = json_response(conn, 200)
    assert options["authenticatorSelection"]["residentKey"] == "required"

    conn =
      conn
      |> recycle()
      |> post(~p"/account/passkeys", %{"response" => attestation(key, options["challenge"])})

    assert json_response(conn, 200) == %{}

    # Sign in from a fresh browser.
    conn = build_conn() |> post(~p"/login/passkey/options")
    %{"publicKey" => %{"challenge" => challenge}} = json_response(conn, 200)
    conn = conn |> recycle() |> post(~p"/login/passkey", assertion(key, challenge, 1))
    assert json_response(conn, 200) == %{"redirect" => "/"}

    assert %{"token" => token} =
             conn |> recycle() |> post(~p"/api/socket-token") |> json_response(200)

    assert {:ok, user_id} = RefmdWeb.SocketToken.verify(token)
    assert user_id == user.id

    # A repeated counter suggests a cloned authenticator.
    conn = build_conn() |> post(~p"/login/passkey/options")
    %{"publicKey" => %{"challenge" => challenge}} = json_response(conn, 200)
    conn = conn |> recycle() |> post(~p"/login/passkey", assertion(key, challenge, 1))
    assert json_response(conn, 403)
  end

  test "rejects an assertion for another challenge or an unknown key" do
    conn = build_conn() |> post(~p"/login/passkey/options")
    %{"publicKey" => %{"challenge" => _}} = json_response(conn, 200)
    key = authenticator()
    other = b64(:crypto.strong_rand_bytes(32))
    conn = conn |> recycle() |> post(~p"/login/passkey", assertion(key, other, 1))
    assert json_response(conn, 403)
  end

  test "registration needs a signed-in user" do
    assert build_conn() |> post(~p"/account/passkeys/options") |> json_response(403)
  end
end
