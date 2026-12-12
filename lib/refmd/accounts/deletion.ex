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

  alias Refmd.{Protocol, Repo}
  alias Refmd.Accounts.{Email, LoginCodes, SignOut, User}
  alias Refmd.Sync.{Memberships, ObjectType, Quotas, Retention, Scopes}

  require ObjectType

  @owner_role <<0::128>>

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
    if is_binary(user.hashed_password) and user.hashed_password != "" do
      strategy = AshAuthentication.Info.strategy!(User, :password)

      if strategy.hash_provider.valid?(password, user.hashed_password),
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
            state = Protocol.workspace_view_state(view)
            members = state.members
            owners = for {member, @owner_role, _} <- members, do: member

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
    attributed =
      from(s in "scopes",
        where: s.kind == "workspace" and s.creator == ^account and is_nil(s.deleted_at),
        select: s.scope_id
      )
      |> Repo.all()

    (shared_workspaces ++ attributed)
    |> Enum.uniq()
    |> Enum.each(fn workspace ->
      remaining_owners = Memberships.owners(workspace) -- [account]

      case remaining_owners do
        [] -> Quotas.reassign_creator(workspace, nil)
        owners -> Quotas.reassign_creator(workspace, Enum.min(owners))
      end
    end)
  end

  # Keeps minimal public `account_record` objects if any active workspace still
  # references this account's historical signatures; purges everything else
  # (recovery backups, device transfers, notifications), or purges the whole
  # scope when no active workspace references it.
  defp cleanup_account_scope(account) do
    referenced? =
      from(o in "objects",
        join: s in "scopes",
        on: s.kind == o.scope_kind and s.scope_id == o.scope_id,
        where:
          o.scope_kind == "workspace" and is_nil(s.deleted_at) and
            fragment("? = ANY(?)", ^account, o.account_ids),
        limit: 1,
        select: 1
      )
      |> Repo.exists?()

    if referenced? do
      from(o in "objects",
        where:
          o.scope_kind == "account" and o.scope_id == ^account and
            o.object_type != ^ObjectType.account_record()
      )
      |> Repo.delete_all()

      Quotas.recount_scope(:account, account)
    else
      from(o in "objects", where: o.scope_kind == "account" and o.scope_id == ^account)
      |> Repo.delete_all()

      from(s in "scopes", where: s.kind == "account" and s.scope_id == ^account)
      |> Repo.delete_all()

      Scopes.stop(:account, account)
    end
  end

  defp cleanup_account_invitations(account, email) do
    from(i in "invitations",
      where:
        i.inviter_account == ^account or i.accepted_account == ^account or
          fragment("lower(?::text) = lower(?)", i.email, ^email)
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
    subject = "user?id=#{user_id}"
    user_uuid = Ecto.UUID.dump!(user_id)

    Repo.transaction(fn ->
      from(u in "user_identities", where: u.user_id == ^user_uuid) |> Repo.delete_all()
      from(p in "passkeys", where: p.user_id == ^user_uuid) |> Repo.delete_all()

      from(c in "login_codes",
        where: fragment("lower(?::text) = lower(?)", c.email, ^email_str)
      )
      |> Repo.delete_all()

      from(t in "tokens", where: t.subject == ^subject) |> Repo.delete_all()
      from(r in "attesto_refresh_tokens", where: r.subject == ^user_id) |> Repo.delete_all()
      from(a in "attesto_authorization_codes", where: a.subject == ^user_id) |> Repo.delete_all()
      from(g in "attesto_consent_grants", where: g.subject == ^user_id) |> Repo.delete_all()
      Ash.destroy!(user, authorize?: false)
    end)
  end
end
