defmodule Refmd.Accounts.LoginCode do
  @moduledoc """
  A one-time login code, sent by email (requirement F-ACCT-1) or issued by an
  operator (requirement F-ACCT-2). Only a keyed hash of the code is stored.
  """

  use Ash.Resource,
    otp_app: :refmd,
    domain: Refmd.Accounts,
    data_layer: AshPostgres.DataLayer

  postgres do
    table "login_codes"
    repo Refmd.Repo
  end

  actions do
    defaults [:read, :destroy]

    create :create do
      primary? true
      accept [:email, :code_hash, :purpose, :expires_at]
    end
  end

  attributes do
    uuid_primary_key :id
    attribute :email, :ci_string, allow_nil?: false, public?: true
    attribute :code_hash, :binary, allow_nil?: false, sensitive?: true

    attribute :purpose, :atom do
      allow_nil? false
      public? true

      constraints one_of: [
                    :email,
                    :operator,
                    :confirm,
                    :delete_account,
                    :password_reset,
                    :email_change
                  ]
    end

    attribute :expires_at, :utc_datetime_usec, allow_nil?: false, public?: true
    attribute :attempts, :integer, allow_nil?: false, default: 0, public?: true
    create_timestamp :inserted_at
  end
end
