defmodule Refmd.Accounts.Token do
  @moduledoc """
  Tokens issued to signed-in users, stored so that they can be revoked.
  """

  use Ash.Resource,
    otp_app: :refmd,
    domain: Refmd.Accounts,
    data_layer: AshPostgres.DataLayer,
    extensions: [AshAuthentication.TokenResource]

  postgres do
    table "tokens"
    repo Refmd.Repo
  end

  # Revoking every token of a user, when its password changes or is
  # discarded, reads tokens through the primary read action.
  actions do
    defaults [:read]
  end
end
