defmodule RefmdWeb.Plugs.RawBodyReader do
  @moduledoc """
  Custom `Plug.Parsers` `body_reader` that preserves the exact raw HTTP body
  bytes in `conn.private[:refmd_raw_body]` for `/_refmd/*` S2S endpoints (up to
  16 MiB) so `RefmdWeb.Plugs.S2sAuth` can verify `SHA-384("refmd.v1.s2s-body-hash", body)`
  even after `Plug.Parsers` decodes JSON.

  For all other paths, delegates directly to
  `AttestoPhoenix.DuplicateParameterGuard.read_body/2` with zero extra buffering.
  """

  @max_s2s_body_bytes 16 * 1024 * 1024
  @max_presence_body_bytes 64 * 1024

  def read_body(%Plug.Conn{path_info: ["_refmd" | _] = path_info} = conn, opts) do
    max_bytes =
      case path_info do
        ["_refmd", "federation", "v1", "presence"] -> @max_presence_body_bytes
        _ -> @max_s2s_body_bytes
      end

    opts = Keyword.put(opts, :length, max_bytes)

    case Plug.Conn.read_body(conn, opts) do
      {:ok, chunk, conn} ->
        prev = conn.private[:refmd_raw_body] || ""
        combined = prev <> chunk

        if byte_size(combined) > max_bytes do
          {:more, chunk, conn}
        else
          {:ok, chunk, Plug.Conn.put_private(conn, :refmd_raw_body, combined)}
        end

      {:more, chunk, conn} ->
        prev = conn.private[:refmd_raw_body] || ""
        combined = prev <> chunk

        if byte_size(combined) > max_bytes do
          {:more, chunk, conn}
        else
          {:more, chunk, Plug.Conn.put_private(conn, :refmd_raw_body, combined)}
        end

      other ->
        other
    end
  end

  def read_body(conn, opts) do
    AttestoPhoenix.DuplicateParameterGuard.read_body(conn, opts)
  end
end
