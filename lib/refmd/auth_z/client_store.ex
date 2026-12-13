defmodule Refmd.AuthZ.ClientStore do
  @moduledoc """
  The OAuth clients of the server: the native desktop client and the
  command-line client. Both are public native clients (RFC 8252) that use the
  authorization code flow with PKCE and a loopback redirect on any port.
  """

  @behaviour AttestoPhoenix.ClientStore

  @redirect_uris ["http://127.0.0.1/oauth/callback", "http://[::1]/oauth/callback"]

  @clients %{
    "refmd-desktop" => %{id: "refmd-desktop", name: "RefMD", consent_name: "RefMD for desktop"},
    "refmd-cli" => %{
      id: "refmd-cli",
      name: "RefMD command line",
      consent_name: "the RefMD command line"
    }
  }

  @doc "Human-readable name for the consent prompt."
  @spec consent_name(String.t() | nil) :: String.t()
  def consent_name(client_id) when is_binary(client_id) do
    case Map.get(@clients, client_id) do
      %{consent_name: name} -> name
      _ -> client_id
    end
  end

  def consent_name(_), do: ""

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
