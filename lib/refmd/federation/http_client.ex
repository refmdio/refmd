defmodule Refmd.Federation.HttpClient do
  @moduledoc """
  ML-DSA-87 signed outbound S2S HTTP client built on
  `Refmd.Federation.HttpTransport`.
  """

  alias Refmd.Federation.{Config, HttpTransport, ServerKeyStore}
  alias Refmd.Protocol

  @doc "Performs an unsigned GET request (used for `.well-known` and `/_refmd/key/v1/server`)."
  @spec unsigned_get(String.t(), String.t(), keyword()) ::
          {:ok, %{status: non_neg_integer(), headers: list(), body: binary()}} | {:error, term()}
  def unsigned_get(server_name, path_and_query, opts \\ []) do
    HttpTransport.unsigned_get(server_name, path_and_query, opts)
  end

  @doc "Resolves `server_name` through at most 1 `.well-known/refmd/server` hop."
  @spec resolve_server_target(String.t(), keyword()) :: {:ok, String.t()} | {:error, term()}
  def resolve_server_target(server_name, opts \\ []) do
    HttpTransport.resolve_server_target(server_name, opts)
  end

  @doc "Clears in-memory `.well-known` and circuit-breaker ETS caches (used in tests)."
  defdelegate clear_caches(), to: HttpTransport

  @doc "Performs an ML-DSA-87 signed S2S HTTP request (`GET`, `POST`, `PUT`, `DELETE`)."
  @spec signed_request(atom(), String.t(), String.t(), binary() | nil, keyword()) ::
          {:ok, %{status: non_neg_integer(), headers: list(), body: binary()}} | {:error, term()}
  def signed_request(method, destination, path_and_query, body \\ nil, opts \\ [])
      when method in [:get, :post, :put, :delete] and is_binary(destination) and
             is_binary(path_and_query) do
    dest = String.downcase(String.trim(destination))
    raw_body = body || ""
    method_str = method |> Atom.to_string() |> String.upcase()

    with {:ok, target_authority} <- HttpTransport.prepare_destination(dest, opts),
         {:ok, %{key_id: key_id, seed: seed}} <- ServerKeyStore.local_active_key(),
         origin = Config.server_name(),
         ts = Refmd.Clock.now_ms(),
         nonce = :crypto.strong_rand_bytes(16),
         {:ok, sig} <-
           Protocol.s2s_sign_request(
             seed,
             key_id,
             origin,
             dest,
             method_str,
             path_and_query,
             ts,
             nonce,
             raw_body
           ) do
      auth_header = build_auth_header(origin, key_id, ts, nonce, sig)

      headers =
        [
          {"authorization", auth_header},
          {"accept", "application/json"}
        ] ++
          if(body != nil,
            do: [{"content-type", Keyword.get(opts, :content_type, "application/json")}],
            else: []
          ) ++ Keyword.get(opts, :headers, [])

      HttpTransport.request(method, dest, target_authority, path_and_query, headers, body, opts)
    end
  end

  defp build_auth_header(origin, key_id, ts, nonce, sig) do
    nonce_b64 = Base.url_encode64(nonce, padding: false)
    sig_b64 = Base.url_encode64(sig, padding: false)

    ~s(Refmd-S2S origin="#{origin}",key_id="#{key_id}",ts="#{ts}",nonce="#{nonce_b64}",sig="#{sig_b64}")
  end
end
