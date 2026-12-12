defmodule Refmd.Accounts.User do
  @moduledoc """
  A registered user. `account_id` is the identifier of the protocol account
  bound to the user (`docs/sync.md`, section 11.1).

  A user's email address is confirmed once someone proves they receive mail
  there: by a confirmation code after password registration, an email login
  code, an OpenID Connect provider that verified it, or an operator. Until
  then the user cannot sign in, and confirming the address another way
  discards the password that was set without that proof.
  """

  use Ash.Resource,
    otp_app: :refmd,
    domain: Refmd.Accounts,
    data_layer: AshPostgres.DataLayer,
    extensions: [AshAuthentication]

  postgres do
    table "users"
    repo Refmd.Repo
  end

  authentication do
    tokens do
      enabled?(true)
      token_resource(Refmd.Accounts.Token)
      store_all_tokens?(true)
      require_token_presence_for_authentication?(true)
      signing_secret(Refmd.Accounts.Secrets)
    end

    strategies do
      password :password do
        identity_field(:email)
        hash_provider(AshAuthentication.Argon2Provider)
      end

      oidc :oidc do
        client_id(Refmd.Accounts.Secrets)
        client_secret(Refmd.Accounts.Secrets)
        base_url(Refmd.Accounts.Secrets)
        redirect_uri(Refmd.Accounts.Secrets)
        authorization_params(scope: "openid email profile")
        nonce(true)
        identity_resource(Refmd.Accounts.UserIdentity)
        # Operators configure providers that verify email addresses; the
        # register action also requires `email_verified`.
        trust_email_verified?(true)
      end

      github :github do
        client_id(Refmd.Accounts.Secrets)
        client_secret(Refmd.Accounts.Secrets)
        redirect_uri(Refmd.Accounts.Secrets)
        identity_resource(Refmd.Accounts.UserIdentity)
        trust_email_verified?(true)
        # Unproven passwords on unconfirmed accounts are discarded on first
        # verified sign-in in `RefmdWeb.AuthController.success/4`.
        prevent_hijacking?(false)
      end
    end

    add_ons do
      log_out_everywhere do
        apply_on_password_change?(true)
      end
    end
  end

  actions do
    defaults [:read, :destroy]

    read :get_by_subject do
      description "Gets an enabled user by the subject claim of a token."
      argument :subject, :string, allow_nil?: false
      get? true
      prepare AshAuthentication.Preparations.FilterBySubject
      filter expr(is_nil(disabled_at))
    end

    read :active do
      description "Gets an enabled user by identifier."
      argument :id, :uuid, allow_nil?: false
      get? true
      filter expr(id == ^arg(:id) and is_nil(disabled_at))
    end

    read :by_email do
      argument :email, :ci_string, allow_nil?: false
      get? true
      filter expr(email == ^arg(:email))
    end

    read :by_account do
      argument :account_id, :binary, allow_nil?: false
      get? true
      filter expr(account_id == ^arg(:account_id))
    end

    create :register_with_password do
      description "Registers a user with an email address and a password."
      argument :email, :ci_string, allow_nil?: false

      argument :password, :string,
        allow_nil?: false,
        sensitive?: true,
        constraints: [min_length: 12]

      argument :password_confirmation, :string,
        allow_nil?: false,
        sensitive?: true

      change set_attribute(:email, arg(:email))
      validate Refmd.Accounts.Validations.RegistrationAllowed
      change AshAuthentication.GenerateTokenChange
      change AshAuthentication.Strategy.Password.HashPasswordChange
      validate AshAuthentication.Strategy.Password.PasswordConfirmationValidation
    end

    read :sign_in_with_password do
      description "Signs a user in with an email address and a password."
      argument :email, :ci_string, allow_nil?: false
      argument :password, :string, allow_nil?: false, sensitive?: true
      get? true
      filter expr(is_nil(disabled_at) and not is_nil(confirmed_at))
      prepare AshAuthentication.Strategy.Password.SignInPreparation

      metadata :token, :string do
        allow_nil? false
      end
    end

    read :sign_in_with_token do
      description "Exchanges a short-lived sign-in token for a session token."
      argument :token, :string, allow_nil?: false, sensitive?: true
      prepare AshAuthentication.Strategy.Password.SignInWithTokenPreparation

      metadata :token, :string do
        allow_nil? false
      end
    end

    create :register_with_oidc do
      description "Registers or signs in a user through the OpenID Connect provider."
      argument :user_info, :map, allow_nil?: false
      argument :oauth_tokens, :map, allow_nil?: false, sensitive?: true
      upsert? true
      upsert_identity :unique_email
      upsert_fields []

      change AshAuthentication.GenerateTokenChange
      change AshAuthentication.Strategy.OAuth2.IdentityChange
      change Refmd.Accounts.Changes.EmailFromUserInfo
      change set_attribute(:confirmed_at, &DateTime.utc_now/0)
      validate Refmd.Accounts.Validations.RegistrationAllowed
    end

    create :register_with_github do
      description "Registers or signs in a user through GitHub OAuth2."
      argument :user_info, :map, allow_nil?: false
      argument :oauth_tokens, :map, allow_nil?: false, sensitive?: true
      upsert? true
      upsert_identity :unique_email
      upsert_fields []

      change AshAuthentication.GenerateTokenChange
      change AshAuthentication.Strategy.OAuth2.IdentityChange
      change Refmd.Accounts.Changes.EmailFromUserInfo
      change set_attribute(:confirmed_at, &DateTime.utc_now/0)
      validate Refmd.Accounts.Validations.RegistrationAllowed
    end

    create :register_without_password do
      description "Registers a user who signs in with email codes or passkeys."
      argument :email, :ci_string, allow_nil?: false
      upsert? true
      upsert_identity :unique_email
      upsert_fields []
      change set_attribute(:email, arg(:email))
      change set_attribute(:confirmed_at, &DateTime.utc_now/0)
      validate Refmd.Accounts.Validations.RegistrationAllowed
    end

    update :confirm do
      description "Confirms the email address; without `keep_password`, discards an unproven password."
      argument :keep_password, :boolean, default: false
      require_atomic? false

      change fn changeset, _context ->
        if Ash.Changeset.get_data(changeset, :confirmed_at) do
          changeset
        else
          changeset =
            Ash.Changeset.force_change_attribute(changeset, :confirmed_at, DateTime.utc_now())

          if Ash.Changeset.get_argument(changeset, :keep_password),
            do: changeset,
            else: Ash.Changeset.force_change_attribute(changeset, :hashed_password, nil)
        end
      end
    end

    update :sign_out_everywhere do
      description "Ends every session and invalidates every token issued so far."
      change set_attribute(:signed_out_at, &DateTime.utc_now/0)
    end

    update :disable do
      description "Disables a user: it can no longer sign in or use its tokens."
      change set_attribute(:disabled_at, &DateTime.utc_now/0)
    end

    update :enable do
      change set_attribute(:disabled_at, nil)
    end

    update :bind_account do
      description "Binds the user to a protocol account identifier."
      argument :account_id, :binary, allow_nil?: false
      require_atomic? false
      change set_attribute(:account_id, arg(:account_id))
    end

    update :set_password do
      description "Sets or changes the user's password for email/password sign-in."

      argument :password, :string,
        allow_nil?: false,
        sensitive?: true,
        constraints: [min_length: 12]

      argument :password_confirmation, :string,
        allow_nil?: false,
        sensitive?: true

      require_atomic? false

      change fn changeset, _context ->
        password = Ash.Changeset.get_argument(changeset, :password)
        confirmation = Ash.Changeset.get_argument(changeset, :password_confirmation)

        if is_binary(password) and password == confirmation do
          strategy = AshAuthentication.Info.strategy!(Refmd.Accounts.User, :password)

          case strategy.hash_provider.hash(password) do
            {:ok, hashed} ->
              Ash.Changeset.force_change_attribute(changeset, :hashed_password, hashed)

            {:error, reason} ->
              Ash.Changeset.add_error(changeset, field: :password, message: inspect(reason))
          end
        else
          Ash.Changeset.add_error(changeset,
            field: :password_confirmation,
            message: "does not match password"
          )
        end
      end
    end

    update :clear_password do
      description "Removes the user's password hash."
      change set_attribute(:hashed_password, nil)
    end

    update :change_email do
      description "Updates the user's confirmed email address."
      argument :email, :ci_string, allow_nil?: false
      require_atomic? false
      change set_attribute(:email, arg(:email))
      change set_attribute(:confirmed_at, &DateTime.utc_now/0)
    end
  end

  attributes do
    uuid_primary_key :id

    attribute :email, :ci_string do
      allow_nil? false
      public? true
    end

    attribute :hashed_password, :string do
      sensitive? true
    end

    attribute :account_id, :binary do
      public? true
    end

    attribute :disabled_at, :utc_datetime_usec do
      public? true
    end

    attribute :confirmed_at, :utc_datetime_usec do
      public? true
    end

    # Sessions and tokens issued before this time are refused.
    attribute :signed_out_at, :utc_datetime_usec do
      public? true
    end

    create_timestamp :inserted_at
    update_timestamp :updated_at
  end

  identities do
    identity :unique_email, [:email]
    identity :unique_account, [:account_id]
  end
end
