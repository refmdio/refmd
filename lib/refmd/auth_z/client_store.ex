defmodule Refmd.AuthZ.ClientStore do
  @moduledoc """
  The OAuth clients of the server: the native desktop client and the
  command-line client. Both are public native clients (RFC 8252) that use the
  authorization code flow with PKCE and a loopback redirect on any port.
  """

  @behaviour AttestoPhoenix.ClientStore

  @redirect_uris ["http://127.0.0.1/oauth/callback", "http://[::1]/oauth/callback"]

  @clients %{
    "refmd-desktop" => %{id: "refmd-desktop", name: "RefMD"},
    "refmd-cli" => %{id: "refmd-cli", name: "RefMD command line"}
  }

  @doc "The identifiers of the registered clients."
  def client_ids, do: Map.keys(@clients)

  @impl true
  def load_client(client_id) do
    case Map.fetch(@clients, client_id) do
      {:ok, client} -> {:ok, client}
      :error -> {:error, :not_found}
    end
  end

  # Public clients have no secret.
  @impl true
  def verify_client_secret(_client, _secret), do: false

  @impl true
  def verify_dummy_client_secret(_secret), do: false

  @impl true
  def client_id(client), do: client.id

  @impl true
  def client_jwks(_client), do: nil

  @impl true
  def client_auth_method(_client), do: "none"

  @impl true
  def client_mtls_metadata(_client), do: nil

  @impl true
  def client_redirect_uris(_client), do: @redirect_uris

  @impl true
  def client_public?(_client), do: true

  @impl true
  def client_native?(_client), do: true

  @impl true
  def client_requires_mtls?(_client), do: false

  @impl true
  def client_requires_dpop?(_client), do: false

  @impl true
  def client_grant_types(_client), do: ["authorization_code", "refresh_token"]
end
