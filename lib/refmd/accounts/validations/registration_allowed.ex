defmodule Refmd.Accounts.Validations.RegistrationAllowed do
  @moduledoc """
  Allows a new user only while registration is open, the email address has a
  pending invitation (requirement F-ACCT-3), or an operator creates the user.
  Signing in as an existing user through an upserting action is always
  allowed.
  """

  use Ash.Resource.Validation

  require Ash.Query

  @impl true
  def validate(changeset, _opts, _context) do
    email = Ash.Changeset.get_attribute(changeset, :email)

    cond do
      is_nil(email) -> :ok
      changeset.context[:operator] == true -> :ok
      Refmd.Accounts.Methods.registration() == :open -> :ok
      existing?(email) -> :ok
      Refmd.Accounts.Invitations.pending?(email) -> :ok
      true -> {:error, field: :email, message: "registration requires an invitation"}
    end
  end

  defp existing?(email) do
    Refmd.Accounts.User
    |> Ash.Query.filter(email == ^email)
    |> Ash.exists?(authorize?: false)
  end
end
