defmodule Refmd.Accounts.Changes.EmailFromUserInfo do
  @moduledoc """
  Takes the email address that the OpenID Connect provider asserts, if the
  provider states that it has verified it.
  """

  use Ash.Resource.Change

  @impl true
  def change(changeset, _opts, _context) do
    user_info = Ash.Changeset.get_argument(changeset, :user_info) || %{}

    case user_info do
      %{"email" => email, "email_verified" => true} when is_binary(email) ->
        Ash.Changeset.change_attribute(changeset, :email, email)

      _ ->
        Ash.Changeset.add_error(changeset,
          field: :email,
          message: "the provider did not assert a verified email address"
        )
    end
  end
end
