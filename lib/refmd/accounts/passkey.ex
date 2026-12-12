defmodule Refmd.Accounts.Passkey do
  @moduledoc """
  A WebAuthn credential that signs a user in. The public key is stored as its
  COSE encoding.
  """

  use Ash.Resource,
    otp_app: :refmd,
    domain: Refmd.Accounts,
    data_layer: AshPostgres.DataLayer

  postgres do
    table "passkeys"
    repo Refmd.Repo

    references do
      reference :user, on_delete: :delete
    end
  end

  actions do
    defaults [:read, :destroy]

    create :create do
      primary? true
      accept [:user_id, :credential_id, :public_key, :sign_count, :label]
    end

    update :record_use do
      accept [:sign_count]
      change set_attribute(:last_used_at, &DateTime.utc_now/0)
    end

    update :rename do
      accept [:label]
    end
  end

  attributes do
    uuid_primary_key :id
    attribute :credential_id, :binary, allow_nil?: false, public?: true
    attribute :public_key, :binary, allow_nil?: false, public?: true
    attribute :sign_count, :integer, allow_nil?: false, default: 0, public?: true
    attribute :label, :string, public?: true
    attribute :last_used_at, :utc_datetime_usec, public?: true
    create_timestamp :inserted_at
  end

  relationships do
    belongs_to :user, Refmd.Accounts.User, allow_nil?: false, public?: true
  end

  identities do
    identity :unique_credential, [:credential_id]
  end
end
