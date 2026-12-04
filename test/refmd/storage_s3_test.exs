defmodule Refmd.StorageS3Test do
  use ExUnit.Case, async: false

  alias Refmd.Storage.S3

  setup do
    previous = Application.get_env(:refmd, Refmd.Storage)

    Application.put_env(:refmd, Refmd.Storage,
      adapter: S3,
      endpoint: "https://s3.test",
      bucket: "refmd",
      prefix: "chunks",
      region: "eu-central-1",
      access_key_id: "AKIDEXAMPLE",
      secret_access_key: "secret"
    )

    on_exit(fn -> Application.put_env(:refmd, Refmd.Storage, previous) end)
  end

  test "requests are signed and addressed to the bucket" do
    Req.Test.stub(S3, fn conn ->
      assert conn.request_path == "/refmd/chunks/w/attachments/a/0"

      assert ["AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/" <> _] =
               Plug.Conn.get_req_header(conn, "authorization")

      case conn.method do
        "PUT" -> Plug.Conn.send_resp(conn, 200, "")
        "GET" -> Plug.Conn.send_resp(conn, 200, "data")
        "DELETE" -> Plug.Conn.send_resp(conn, 204, "")
      end
    end)

    Application.put_env(:refmd, :s3_req_options, plug: {Req.Test, S3})
    assert :ok = S3.put("w/attachments/a/0", "data")
    assert {:ok, "data"} = S3.get("w/attachments/a/0")
    assert :ok = S3.delete("w/attachments/a/0")
  end
end
