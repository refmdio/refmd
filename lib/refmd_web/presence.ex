defmodule RefmdWeb.Presence do
  @moduledoc """
  The devices connected to each account channel, so that a device waiting to
  be added learns whether any full device of the account is online to
  approve it (`docs/sync.md`, section 11.2).
  """

  use Phoenix.Presence, otp_app: :refmd, pubsub_server: Refmd.PubSub
end
