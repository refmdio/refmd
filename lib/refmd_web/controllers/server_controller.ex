defmodule RefmdWeb.ServerController do
  @moduledoc """
  Server information for clients (`docs/sync.md`, section 2.2).
  """

  use RefmdWeb, :controller

  alias Refmd.Sync.{Codec, Retention}

  def show(conn, _params) do
    quotas = Application.get_env(:refmd, Refmd.Sync.Quotas, [])

    json(conn, %{
      protocol: 1,
      login_methods: Refmd.Accounts.Methods.enabled(),
      registration: Refmd.Accounts.Methods.registration(),
      retention: Retention.bounds(),
      quotas: %{workspace_bytes: quotas[:workspace_bytes], account_bytes: quotas[:account_bytes]},
      limits: %{
        object_bytes: Codec.max_object(),
        submission_bytes: Codec.max_submission(),
        attachment_bytes: 100 * 1024 * 1024
      }
    })
  end
end
