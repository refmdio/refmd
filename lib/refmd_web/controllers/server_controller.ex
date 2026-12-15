defmodule RefmdWeb.ServerController do
  @moduledoc """
  Server information for clients (`docs/sync.md`, section 2.2).
  """

  use RefmdWeb, :controller

  alias Refmd.Sync.{Codec, Quotas, Retention}

  def show(conn, _params) do
    json(conn, %{
      protocol: 1,
      server_name: Refmd.Federation.Config.server_name(),
      federation_enabled: Refmd.Federation.Config.enabled?(),
      capabilities: Refmd.Federation.Config.capabilities(),
      login_methods: Refmd.Accounts.Methods.enabled(),
      registration: Refmd.Accounts.Methods.registration(),
      retention: Retention.bounds(),
      quotas: Quotas.limits(),
      limits: %{
        object_bytes: Codec.max_object(),
        submission_bytes: Codec.max_submission(),
        attachment_bytes: Refmd.Sync.Attachments.max_bytes()
      }
    })
  end
end
