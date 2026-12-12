defmodule Refmd.Accounts do
  @moduledoc """
  Server accounts and login (`docs/sync.md`, sections 2 and 11).

  A user signs in with one of the login methods the operator enables, and is
  bound to the identifier of the protocol account that the user's first client
  creates. Login grants access to the service only; it never grants the
  ability to decrypt protected content.
  """

  use Ash.Domain, otp_app: :refmd

  resources do
    resource Refmd.Accounts.User do
      define :get_user, action: :read, get_by: [:id]
      define :get_active_user, action: :active, args: [:id]
      define :disable_user, action: :disable
      define :sign_out_everywhere, action: :sign_out_everywhere
      define :confirm_user, action: :confirm, args: [{:optional, :keep_password}]
      define :enable_user, action: :enable
      define :get_user_by_email, action: :by_email, args: [:email]
      define :get_user_by_account, action: :by_account, args: [:account_id]
      define :bind_account, action: :bind_account, args: [:account_id]
      define :set_password, action: :set_password, args: [:password, :password_confirmation]
      define :clear_password, action: :clear_password
      define :change_email, action: :change_email, args: [:email]
      define :register_without_password, action: :register_without_password, args: [:email]
    end

    resource Refmd.Accounts.Token
    resource Refmd.Accounts.UserIdentity
    resource Refmd.Accounts.Invitation
    resource Refmd.Accounts.LoginCode
    resource Refmd.Accounts.Passkey
  end
end
