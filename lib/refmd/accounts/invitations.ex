defmodule Refmd.Accounts.Invitations do
  @moduledoc """
  Invitations of email addresses without an account (`docs/sync.md`, section
  11.3). The server holds each signed invitation until the address belongs to
  an account, then tells the devices of every member who may add members to
  the workspace, so that whichever is online adds the account. It forgets an
  invitation once its account is a member, or when such a member dismisses
  it.
  """

  import Ecto.Changeset
  import Ecto.Query

  alias Refmd.Accounts.Invitation
  alias Refmd.Repo
  alias Refmd.Sync.Memberships

  @doc "The PubSub topic on which an account's devices hear of accepted invitations."
  def topic(account), do: "invitations:" <> account

  @doc "Whether `email` has an invitation that no account has accepted yet."
  @spec pending?(String.t()) :: boolean()
  def pending?(email) do
    from(i in Invitation,
      where: fragment("? = ?::citext", i.email, ^email) and is_nil(i.accepted_account)
    )
    |> Repo.exists?()
  end

  @doc """
  Records a signed invitation. A later invitation of the same address to the
  same workspace replaces the earlier one.
  """
  def invite(email, inviter_account, workspace, grant) do
    %Invitation{}
    |> Invitation.changeset(%{
      email: email,
      inviter_account: inviter_account,
      workspace: workspace,
      grant: grant
    })
    |> Repo.insert(
      on_conflict: {:replace, [:inviter_account, :grant]},
      conflict_target: [:email, :workspace],
      returning: true
    )
  end

  @doc """
  The accepted invitations that devices of `account` act on: those of the
  workspaces in which it may add members whose accounts are not members yet.
  Invitations whose accounts became members are forgotten.
  """
  def accepted_for(account) do
    workspaces = Enum.filter(Memberships.list(account), &Memberships.manager?(&1, account))

    from(i in Invitation,
      where: i.workspace in ^workspaces and not is_nil(i.accepted_account)
    )
    |> Repo.all()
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
    from(i in Invitation,
      where: i.accepted_account == ^account and not is_nil(i.grant)
    )
    |> Repo.all()
    |> Enum.count(&(not Memberships.member?(&1.workspace, account)))
  end

  @doc """
  The signed invitations the server holds for `workspace`, newest first.
  Invitations whose accounts became members are forgotten.
  """
  def held(workspace) do
    from(i in Invitation,
      where: i.workspace == ^workspace and not is_nil(i.grant),
      order_by: [desc: i.inserted_at]
    )
    |> Repo.all()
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
    from(i in Invitation,
      where: fragment("? = ?::citext", i.email, ^email) and i.workspace == ^workspace
    )
    |> Repo.all()
    |> Enum.filter(&(&1.inviter_account == account or Memberships.manager?(workspace, account)))
    |> Enum.each(&forget/1)
  end

  # Deletes an invitation, which another channel may have deleted already,
  # and tells the invitee's devices.
  defp forget(invitation) do
    from(i in Invitation, where: i.id == ^invitation.id) |> Repo.delete_all()

    if invitation.accepted_account,
      do: Phoenix.PubSub.broadcast(Refmd.PubSub, topic(invitation.accepted_account), :invitations)
  end

  @doc """
  Marks the pending invitations of `email` as accepted by `account`, and tells
  the devices of every member who may add members to each workspace.
  """
  def accept(email, account) do
    now = DateTime.utc_now()

    invitations =
      from(i in Invitation,
        where: fragment("? = ?::citext", i.email, ^email) and is_nil(i.accepted_account)
      )
      |> Repo.all()

    Enum.each(invitations, fn invitation ->
      invitation =
        invitation
        |> change(accepted_account: account, accepted_at: now)
        |> Repo.update!()

      announce(invitation)
    end)

    if invitations != [] do
      Phoenix.PubSub.broadcast(Refmd.PubSub, topic(account), :invitations)
      Refmd.Push.notify_account(account)
    end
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
    from(i in Invitation,
      where: fragment("? = ?::citext", i.email, ^email),
      order_by: [desc: i.inserted_at]
    )
    |> Repo.all()
    |> Enum.reject(fn inv ->
      is_binary(account) and Memberships.member?(inv.workspace, account)
    end)
  end

  @doc "Declines and removes a received invitation belonging to `email`."
  def decline(id, email) when is_binary(id) do
    with {:ok, uuid} <- Ecto.UUID.cast(id),
         %Invitation{} = inv <-
           Repo.one(
             from(i in Invitation,
               where: i.id == ^uuid and fragment("? = ?::citext", i.email, ^email)
             )
           ) do
      forget(inv)
      :ok
    else
      _ -> {:error, :not_found}
    end
  end

  @doc "Finds a held unaccepted invitation for `workspace` and `email`."
  def find_pending(workspace, email) do
    result =
      Repo.one(
        from(i in Invitation,
          where:
            i.workspace == ^workspace and fragment("? = ?::citext", i.email, ^email) and
              is_nil(i.accepted_account)
        )
      )

    {:ok, result}
  end

  @doc """
  Verifies a signed workspace invitation grant, stores it, and either
  immediately announces/accepts it for an existing bound user or delivers an
  invitation email (rate-limited per recipient address).
  """
  def create_from_grant(inviter_account, workspace, grant, register_url_fun)
      when is_binary(inviter_account) and is_binary(workspace) and is_binary(grant) and
             is_function(register_url_fun, 1) do
    with {:ok, view} when view != nil <- Refmd.Sync.Scopes.view(:workspace, workspace),
         {:ok, ^inviter_account, _role, email} <-
           Refmd.Protocol.federated_workspace_view_accept_invitation(
             view,
             grant,
             Refmd.Clock.now_ms()
           ),
         {:ok, invitation} <- invite(email, inviter_account, workspace, grant) do
      case Refmd.Accounts.get_user_by_email(email) do
        {:ok, %{account_id: <<_::128>> = invitee, confirmed_at: %DateTime{}}} ->
          if invitation.accepted_account do
            announce(invitation)
            Phoenix.PubSub.broadcast(Refmd.PubSub, topic(invitee), :invitations)
            Refmd.Push.notify_account(invitee)
          else
            accept(email, invitee)
          end

        _ ->
          _ = deliver_invitation_email(email, register_url_fun)
      end

      :ok
    else
      {:error, :forbidden} -> {:error, :forbidden}
      {:ok, _other_inviter, _role, _email} -> {:error, :forbidden}
      _ -> {:error, :invalid}
    end
  end

  @doc "Re-sends the invitation email for a held unaccepted invitation."
  def resend_email(workspace, email, register_url_fun)
      when is_binary(workspace) and is_binary(email) and is_function(register_url_fun, 1) do
    case find_pending(workspace, email) do
      {:ok, %Invitation{}} -> deliver_invitation_email(email, register_url_fun)
      _ -> {:error, :not_found}
    end
  end

  # At most five emails an hour to one address, however many workspaces invite it.
  defp deliver_invitation_email(email, register_url_fun) do
    address = String.trim(email)

    case Refmd.RateLimit.hit("invitation:email:" <> String.downcase(address), 60 * 60 * 1000, 5) do
      {:allow, _} ->
        Refmd.Accounts.Email.invitation(address, register_url_fun.(address))
        |> Refmd.Mailer.deliver()

        :ok

      {:deny, _} ->
        {:error, :rate_limited}
    end
  end

  @doc "Deletes every invitation held for a deleted workspace and notifies waiting invitees."
  def delete_workspace(workspace) do
    from(i in Invitation, where: i.workspace == ^workspace)
    |> Repo.all()
    |> Enum.each(&forget/1)

    :ok
  end
end
