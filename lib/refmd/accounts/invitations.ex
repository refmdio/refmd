defmodule Refmd.Accounts.Invitations do
  @moduledoc """
  Invitations of email addresses without an account (`docs/sync.md`, section
  11.3). The server holds each signed invitation until the address belongs to
  an account, then tells the devices of every member who may add members to
  the workspace, so that whichever is online adds the account. It forgets an
  invitation once its account is a member, or when such a member dismisses
  it.
  """

  require Ash.Query

  alias Refmd.Accounts.Invitation
  alias Refmd.Sync.Memberships

  @doc "The PubSub topic on which an account's devices hear of accepted invitations."
  def topic(account), do: "invitations:" <> account

  @doc "Whether `email` has an invitation that no account has accepted yet."
  @spec pending?(String.t() | Ash.CiString.t()) :: boolean()
  def pending?(email) do
    Invitation
    |> Ash.Query.filter(email == ^email and is_nil(accepted_account))
    |> Ash.exists?()
  end

  @doc """
  Records a signed invitation. A later invitation of the same address to the
  same workspace replaces the earlier one.
  """
  def invite(email, inviter_account, workspace, grant) do
    Invitation
    |> Ash.Changeset.for_create(:create, %{
      email: email,
      inviter_account: inviter_account,
      workspace: workspace,
      grant: grant
    })
    |> Ash.create(
      upsert?: true,
      upsert_identity: :unique_invitation,
      upsert_fields: [:inviter_account, :grant]
    )
  end

  @doc """
  The accepted invitations that devices of `account` act on: those of the
  workspaces in which it may add members whose accounts are not members yet.
  Invitations whose accounts became members are forgotten.
  """
  def accepted_for(account) do
    workspaces = Enum.filter(Memberships.list(account), &Memberships.manager?(&1, account))

    Invitation
    |> Ash.Query.filter(workspace in ^workspaces and not is_nil(accepted_account))
    |> Ash.read!()
    |> Enum.reject(fn invitation ->
      if Memberships.member?(invitation.workspace, invitation.accepted_account) do
        forget(invitation)
        true
      else
        false
      end
    end)
  end

  @doc """
  How many invitations wait for `account` to be added: those its address
  accepted, of workspaces it is not a member of yet. The invitee's devices
  learn only this number.
  """
  def waiting_count(account) do
    Invitation
    |> Ash.Query.filter(accepted_account == ^account and not is_nil(grant))
    |> Ash.read!()
    |> Enum.count(&(not Memberships.member?(&1.workspace, account)))
  end

  @doc """
  The signed invitations the server holds for `workspace`, newest first.
  Invitations whose accounts became members are forgotten.
  """
  def held(workspace) do
    Invitation
    |> Ash.Query.filter(workspace == ^workspace and not is_nil(grant))
    |> Ash.Query.sort(inserted_at: :desc)
    |> Ash.read!()
    |> Enum.reject(fn invitation ->
      member? =
        invitation.accepted_account != nil and
          Memberships.member?(workspace, invitation.accepted_account)

      if member?, do: forget(invitation)
      member?
    end)
  end

  @doc """
  Forgets an invitation that a member who may add members to its workspace,
  or its inviter, has acted on.
  """
  def dismiss(account, email, workspace) do
    Invitation
    |> Ash.Query.filter(email == ^email and workspace == ^workspace)
    |> Ash.read!()
    |> Enum.filter(&(&1.inviter_account == account or Memberships.manager?(workspace, account)))
    |> Enum.each(&forget/1)
  end

  # Deletes an invitation, which another channel may have deleted already,
  # and tells the invitee's devices.
  defp forget(invitation) do
    id = invitation.id

    Invitation
    |> Ash.Query.filter(id == ^id)
    |> Ash.bulk_destroy!(:destroy, %{}, return_errors?: true)

    if invitation.accepted_account,
      do: Phoenix.PubSub.broadcast(Refmd.PubSub, topic(invitation.accepted_account), :invitations)
  end

  @doc """
  Marks the pending invitations of `email` as accepted by `account`, and tells
  the devices of every member who may add members to each workspace.
  """
  def accept(email, account) do
    Invitation
    |> Ash.Query.filter(email == ^email and is_nil(accepted_account))
    |> Ash.read!()
    |> Enum.each(fn invitation ->
      invitation =
        invitation |> Ash.Changeset.for_update(:accept, %{account: account}) |> Ash.update!()

      announce(invitation)
    end)
  end

  @doc "Tells the devices of the workspace's managers about an accepted invitation."
  def announce(invitation) do
    invitation.workspace
    |> Memberships.managers()
    |> Enum.each(fn manager ->
      Phoenix.PubSub.broadcast(
        Refmd.PubSub,
        topic(manager),
        {:invitation_accepted, invitation}
      )
    end)
  end

  @doc "Lists invitations addressed to `email` that have not yet resulted in membership."
  def received_for(email, account) do
    Invitation
    |> Ash.Query.filter(email == ^email)
    |> Ash.Query.sort(inserted_at: :desc)
    |> Ash.read!()
    |> Enum.reject(fn inv ->
      is_binary(account) and Memberships.member?(inv.workspace, account)
    end)
  end

  @doc "Declines and removes a received invitation belonging to `email`."
  def decline(id, email) when is_binary(id) do
    case Ecto.UUID.cast(id) do
      {:ok, uuid} ->
        Invitation
        |> Ash.Query.filter(id == ^uuid and email == ^email)
        |> Ash.read_one()
        |> case do
          {:ok, %Invitation{} = inv} ->
            forget(inv)
            :ok

          _ ->
            {:error, :not_found}
        end

      :error ->
        {:error, :not_found}
    end
  end

  @doc "Finds a held unaccepted invitation for `workspace` and `email`."
  def find_pending(workspace, email) do
    Invitation
    |> Ash.Query.filter(workspace == ^workspace and email == ^email and is_nil(accepted_account))
    |> Ash.read_one()
  end

  @doc "Deletes every invitation held for a deleted workspace and notifies waiting invitees."
  def delete_workspace(workspace) do
    invitations =
      Invitation
      |> Ash.Query.filter(workspace == ^workspace)
      |> Ash.read!()

    Enum.each(invitations, &forget/1)
    :ok
  end
end
