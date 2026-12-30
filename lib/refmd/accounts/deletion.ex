defmodule Refmd.Accounts.Deletion do
  @moduledoc """
  Self-service and operator account deletion, plus orphaned-account cleanup
  after cryptographic account reset.

  Personal workspaces (where the account is the sole member) are purged
  automatically. Shared workspaces where the account is the sole remaining
  owner block self-service deletion until the user either deletes each
  workspace or transfers ownership to another member (unless `force: true` is
  passed by an operator).
  """

  import Ecto.Query

  alias Refmd.{Accounts, Protocol, Repo}
  alias Refmd.Accounts.{Email, LoginCodes, Password, Sessions, SignOut, User}
  alias Refmd.Sync.{Memberships, Quotas, Retention, Scopes}

  @doc """
  Classifies the active workspaces of `user` to preview what deleting the
  account affects.
  """
  @spec preview(User.t()) :: %{
          personal_workspaces: [binary()],
          blocking_shared_workspaces: [binary()],
          shared_workspaces: [binary()]
        }
  def preview(%User{account_id: nil}) do
    %{personal_workspaces: [], blocking_shared_workspaces: [], shared_workspaces: []}
  end

  def preview(%User{account_id: account}) when is_binary(account) do
    classify_workspaces(account)
  end

  @doc "Issues and emails an 8-digit confirmation code for deleting `user`."
  @spec send_code(User.t()) :: :ok | {:error, :rate_limited | term()}
  def send_code(%User{email: email}) do
    address = to_string(email)

    case Refmd.RateLimit.hit("delete_account:code:" <> String.downcase(address), 600_000, 5) do
      {:allow, _} ->
        with {:ok, code} <- LoginCodes.issue(address, :delete_account) do
          Email.delete_account_code(address, code) |> Refmd.Mailer.deliver()
          :ok
        end

      {:deny, _} ->
        {:error, :rate_limited}
    end
  end

  @doc """
  Permanently deletes `user` and all owned personal data.

  Options:
  - `:reauth` — `{:password, password}`, `{:code, code}`, or `:operator`
  - `:force` — boolean (default `false`); when `true`, purges blocking shared
    workspaces as well (intended for operator CLI)
  """
  @spec delete(User.t(), keyword()) ::
          :ok
          | {:error,
             :reauth_required
             | :invalid_credentials
             | {:blocking_workspaces, [binary()]}}
  def delete(%User{} = user, opts \\ []) do
    force? = Keyword.get(opts, :force, false)
    reauth = Keyword.get(opts, :reauth)

    with :ok <- verify_reauth(user, reauth),
         %{
           personal_workspaces: personal,
           blocking_shared_workspaces: blocking,
           shared_workspaces: shared
         } <- preview(user),
         :ok <- check_blocking(blocking, force?) do
      email = to_string(user.email)
      account = user.account_id

      # End every session and disconnect all sockets first.
      {:ok, user} = SignOut.everywhere(user)

      # Purge personal workspaces (and blocking ones when forced by operator).
      workspaces_to_purge = if force?, do: personal ++ blocking, else: personal
      Enum.each(workspaces_to_purge, &Retention.purge_workspace/1)

      # Transfer quota attribution on remaining shared workspaces where this
      # account was recorded as creator.
      if is_binary(account) do
        reassign_owned_quotas(account, shared)
        cleanup_account_scope(account)
        cleanup_account_invitations(account, email)
      else
        cleanup_email_invitations(email)
      end

      # Remove server-side user credentials, sessions, OAuth grants, and record.
      delete_user_records(user)

      Email.account_deleted(email) |> Refmd.Mailer.deliver()
      :ok
    end
  end

  @doc """
  Binds `user_id` to `account`, cleans up any previously bound orphaned
  account, and accepts pending workspace invitations for the user's email.
  """
  @spec bind_and_accept(Ecto.UUID.t(), binary()) :: :ok | :error
  def bind_and_accept(user_id, account) when is_binary(user_id) and is_binary(account) do
    with {:ok, user} <- Accounts.get_user(user_id),
         previous = user.account_id,
         {:ok, user} <- Accounts.bind_account(user, account) do
      if is_binary(previous) and previous != account do
        cleanup_orphaned_account(previous)
      end

      Refmd.Accounts.Invitations.accept(user.email, account)
      :ok
    else
      _ -> :error
    end
  end

  @doc """
  Cleans up an orphaned protocol account after a user performs an E2EE account
  reset (`{"reset": true}`): purges personal-only workspaces, transfers quota
  attribution on remaining shared workspaces, and trims or purges the old
  account scope.
  """
  @spec cleanup_orphaned_account(binary()) :: :ok
  def cleanup_orphaned_account(old_account) when is_binary(old_account) do
    %{
      personal_workspaces: personal,
      shared_workspaces: shared
    } = classify_workspaces(old_account)

    Enum.each(personal, &Retention.purge_workspace/1)
    reassign_owned_quotas(old_account, shared)
    cleanup_account_scope(old_account)
    :ok
  end

  defp verify_reauth(_user, :operator), do: :ok

  defp verify_reauth(%User{} = user, {:password, password}) when is_binary(password) do
    if Password.has_password?(user) do
      if Password.valid?(password, user.hashed_password),
        do: :ok,
        else: {:error, :invalid_credentials}
    else
      {:error, :reauth_required}
    end
  end

  defp verify_reauth(%User{email: email}, {:code, code}) when is_binary(code) do
    case LoginCodes.verify_purpose(to_string(email), code, :delete_account) do
      :ok -> :ok
      :error -> {:error, :invalid_credentials}
    end
  end

  defp verify_reauth(_user, _), do: {:error, :reauth_required}

  defp check_blocking([], _force?), do: :ok
  defp check_blocking(_blocking, true), do: :ok
  defp check_blocking(blocking, false), do: {:error, {:blocking_workspaces, blocking}}

  defp classify_workspaces(account) do
    account
    |> Memberships.list()
    |> Enum.reduce(
      %{personal_workspaces: [], blocking_shared_workspaces: [], shared_workspaces: []},
      fn workspace, acc ->
        case Scopes.view(:workspace, workspace) do
          {:ok, view} when view != nil ->
            state = Protocol.federated_workspace_view_state(view)
            members = state.members
            owners = Memberships.owners_from_members(members)

            cond do
              state.deleted ->
                acc

              length(members) <= 1 ->
                Map.update!(acc, :personal_workspaces, &[workspace | &1])

              owners == [account] ->
                Map.update!(acc, :blocking_shared_workspaces, &[workspace | &1])

              true ->
                Map.update!(acc, :shared_workspaces, &[workspace | &1])
            end

          _ ->
            acc
        end
      end
    )
    |> Map.new(fn {k, v} -> {k, Enum.reverse(v)} end)
  end

  defp reassign_owned_quotas(account, shared_workspaces) do
    attributed = Quotas.workspaces_attributed_to(account)

    (shared_workspaces ++ attributed)
    |> Enum.uniq()
    |> Enum.map(fn workspace ->
      remaining_owners = Memberships.owners(workspace) -- [account]
      new_creator = if remaining_owners == [], do: nil, else: Enum.min(remaining_owners)
      {workspace, new_creator}
    end)
    |> Quotas.reassign_creators()
  end

  defp cleanup_account_scope(account), do: Retention.cleanup_account_scope(account)

  defp cleanup_account_invitations(account, email) do
    from(i in "invitations",
      where:
        i.inviter_account == ^account or i.accepted_account == ^account or
          fragment("lower(?::text) = lower(?)", i.email, ^email)
    )
    |> Repo.delete_all()

    from(fi in "federated_invites",
      where: fi.inviter_account == ^account or fi.invitee_account == ^account
    )
    |> Repo.delete_all()
  end

  defp cleanup_email_invitations(email) do
    from(i in "invitations",
      where: fragment("lower(?::text) = lower(?)", i.email, ^email)
    )
    |> Repo.delete_all()
  end

  defp delete_user_records(%User{id: user_id, email: email} = user) do
    email_str = to_string(email)
    user_uuid = Ecto.UUID.dump!(user_id)

    Repo.transaction(fn ->
      from(u in "user_identities", where: u.user_id == ^user_uuid) |> Repo.delete_all()
      from(p in "passkeys", where: p.user_id == ^user_uuid) |> Repo.delete_all()

      from(c in "login_codes",
        where: fragment("lower(?::text) = lower(?)", c.email, ^email_str)
      )
      |> Repo.delete_all()

      Sessions.delete_all_for_user(user_id)
      Accounts.delete_user!(user)
    end)
  end
end
