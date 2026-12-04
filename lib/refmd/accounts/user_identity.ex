defmodule Refmd.Accounts.UserIdentity do
  @moduledoc """
  A user's identity at the OpenID Connect provider: the provider's issuer and
  subject, which identify the end user stably.
  """

  use Ash.Resource,
    otp_app: :refmd,
    domain: Refmd.Accounts,
    data_layer: AshPostgres.DataLayer,
    extensions: [AshAuthentication.UserIdentity]

  postgres do
    table "user_identities"
    repo Refmd.Repo
  end

  user_identity do
    user_resource(Refmd.Accounts.User)
  end
end
