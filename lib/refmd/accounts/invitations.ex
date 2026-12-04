defmodule Refmd.Accounts.Invitations do
  @moduledoc """
  Pending email invitations (`docs/sync.md`, section 11.3). When an invited
  email address becomes bound to an account, the inviting account's devices
  are told on their account channel, so that one of them adds the new member.
  """

  require Ash.Query

  alias Refmd.Accounts.Invitation

  @doc "Whether `email` has an invitation that no account has accepted yet."
  @spec pending?(String.t() | Ash.CiString.t()) :: boolean()
  def pending?(email) do
    Invitation
    |> Ash.Query.filter(email == ^email and is_nil(accepted_account))
    |> Ash.exists?()
  end

  @doc "Records an invitation, or returns the existing one for the same workspace."
  def invite(email, inviter_account, workspace) do
    Invitation
    |> Ash.Changeset.for_create(:create, %{
      email: email,
      inviter_account: inviter_account,
      workspace: workspace
    })
    |> Ash.create(upsert?: true, upsert_identity: :unique_invitation, upsert_fields: [])
  end

  @doc "The invitations an account has issued that have been accepted."
  def accepted_by_inviter(inviter_account) do
    Invitation
    |> Ash.Query.filter(inviter_account == ^inviter_account and not is_nil(accepted_account))
    |> Ash.read!()
  end

  @doc "Deletes an accepted invitation that the inviting account has acted on."
  def dismiss(inviter_account, email, workspace) do
    Invitation
    |> Ash.Query.filter(
      inviter_account == ^inviter_account and email == ^email and workspace == ^workspace
    )
    |> Ash.bulk_destroy!(:destroy, %{}, return_errors?: true)
  end

  @doc """
  Marks the pending invitations of `email` as accepted by `account`, and
  announces each to the inviting account's channel.
  """
  def accept(email, account) do
    Invitation
    |> Ash.Query.filter(email == ^email and is_nil(accepted_account))
    |> Ash.read!()
    |> Enum.each(fn invitation ->
      invitation =
        invitation |> Ash.Changeset.for_update(:accept, %{account: account}) |> Ash.update!()

      Phoenix.PubSub.broadcast(
        Refmd.PubSub,
        "invitations:" <> invitation.inviter_account,
        {:invitation_accepted, invitation}
      )
    end)
  end
end
