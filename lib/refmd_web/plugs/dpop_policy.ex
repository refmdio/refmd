defmodule RefmdWeb.Plugs.DpopPolicy do
  @moduledoc """
  Enforces RefMD's DPoP signing algorithm policy across OAuth authorization
  server endpoints and discovery metadata.

  RefMD never accepts 256-bit elliptic curves (`ES256`, `Ed25519`, `EdDSA`) for
  DPoP proofs: it requires RFC 9964 `ML-DSA-87` wherever the runtime supports
  it, with `ES384` (NIST P-384) permitted only on OpenSSL 3.0 hosts lacking
  ML-DSA support.
  """

  import Plug.Conn

  @behaviour Plug

  @metadata_paths [
    "/.well-known/oauth-authorization-server",
    "/.well-known/oauth-protected-resource"
  ]

  @impl true
  def init(opts), do: opts

  @impl true
  def call(%Plug.Conn{} = conn, _opts) do
    conn
    |> maybe_filter_metadata()
    |> enforce_dpop_header()
  end

  defp maybe_filter_metadata(%Plug.Conn{method: "GET", request_path: path} = conn)
       when path in @metadata_paths do
    register_before_send(conn, fn conn ->
      with 200 <- conn.status,
           body when is_binary(body) <- IO.iodata_to_binary(conn.resp_body),
           {:ok, decoded} when is_map(decoded) <- JSON.decode(body),
           true <- Map.has_key?(decoded, "dpop_signing_alg_values_supported") do
        updated =
          Map.put(
            decoded,
            "dpop_signing_alg_values_supported",
            RefmdWeb.OAuth.dpop_allowed_algs()
          )

        %{conn | resp_body: JSON.encode!(updated)}
      else
        _ -> conn
      end
    end)
  end

  defp maybe_filter_metadata(conn), do: conn

  defp enforce_dpop_header(%Plug.Conn{} = conn) do
    case get_req_header(conn, "dpop") do
      [proof] when is_binary(proof) ->
        case extract_alg(proof) do
          {:ok, alg} ->
            if alg in RefmdWeb.OAuth.dpop_allowed_algs() do
              conn
            else
              conn
              |> put_resp_header("cache-control", "no-store")
              |> put_resp_content_type("application/json")
              |> send_resp(
                400,
                JSON.encode!(%{
                  "error" => "invalid_dpop_proof",
                  "error_description" => "unsupported DPoP signing algorithm"
                })
              )
              |> halt()
            end

          :error ->
            # Let Attesto report standard RFC 9449 malformed-proof errors.
            conn
        end

      _ ->
        conn
    end
  end

  defp extract_alg(proof) do
    with [encoded_header | _] <- String.split(proof, ".", parts: 3),
         {:ok, raw} <- Base.url_decode64(encoded_header, padding: false),
         {:ok, %{"alg" => alg}} when is_binary(alg) <- JSON.decode(raw) do
      {:ok, alg}
    else
      _ -> :error
    end
  end
end
