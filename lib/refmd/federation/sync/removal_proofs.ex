defmodule Refmd.Federation.Sync.RemovalProofs do
  @moduledoc """
  30-day workspace removal proof retention and asynchronous workspace purge
  after the last local member leaves a federated workspace.
  """

  import Ecto.Query

  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.{Codec, Objects, Scopes}

  @proof_ttl_days 30

  @doc false
  def handle_last_local_member_left(workspace) do
    if still_no_local_members?(workspace) do
      persist_removal_proofs(workspace)
      purge_local_workspace_state(workspace)
    end

    :ok
  end

  @doc "Fetches a stored 30-day removal proof if the workspace was hard-deleted after last local leave."
  @spec stored_removal_proof(binary(), binary()) :: %{entries: binary(), accounts: list()} | nil
  def stored_removal_proof(<<_::128>> = workspace, <<_::128>> = account) do
    now = DateTime.utc_now()

    case Repo.one(
           from(p in "removed_workspace_proofs",
             where: p.workspace == ^workspace and p.account == ^account and p.expires_at > ^now,
             select: {p.entries_batch, p.accounts_json}
           )
         ) do
      {entries_batch, accounts_json} ->
        case JSON.decode(accounts_json) do
          {:ok, accounts} when is_list(accounts) ->
            %{entries: entries_batch, accounts: accounts}

          _ ->
            nil
        end

      nil ->
        nil
    end
  end

  defp still_no_local_members?(workspace) do
    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        state = Protocol.federated_workspace_view_state(view)
        member_ids = Enum.map(state.members, &elem(&1, 0))

        not state.deleted and not has_active_local_member?(member_ids)

      _ ->
        false
    end
  end

  defp has_active_local_member?([]), do: false

  defp has_active_local_member?(member_ids) do
    from(u in Refmd.Accounts.User,
      where: u.account_id in ^member_ids and is_nil(u.disabled_at),
      select: 1,
      limit: 1
    )
    |> Repo.exists?()
  end

  defp persist_removal_proofs(workspace) do
    auth_entries = Objects.workspace_auth_entries(workspace)

    account_ids =
      auth_entries
      |> Enum.flat_map(fn {_, _, _, _, ids} -> ids || [] end)
      |> Enum.uniq()

    local_removed = local_account_ids(account_ids)

    if auth_entries != [] and local_removed != [] do
      now = DateTime.utc_now()
      expires_at = DateTime.add(now, @proof_ttl_days * 86_400, :second)
      entries_batch = encode_entries_batch(auth_entries)
      accounts_json = encode_accounts_json(account_ids)

      rows =
        build_proof_rows(workspace, local_removed, entries_batch, accounts_json, expires_at, now)

      Repo.insert_all("removed_workspace_proofs", rows,
        on_conflict: {:replace, [:entries_batch, :accounts_json, :expires_at, :updated_at]},
        conflict_target: [:workspace, :account]
      )
    end
  end

  defp local_account_ids([]), do: []

  defp local_account_ids(account_ids) do
    from(u in Refmd.Accounts.User,
      where: u.account_id in ^account_ids,
      select: u.account_id
    )
    |> Repo.all()
  end

  defp encode_entries_batch(auth_entries) do
    auth_entries
    |> Enum.map(fn {pos, stored, type, bytes, _} ->
      {pos, Objects.to_unix_ms(stored), type, bytes}
    end)
    |> Codec.encode_batch(true)
  end

  defp encode_accounts_json(account_ids) do
    account_ids
    |> Enum.map(fn id ->
      %{
        "account" => Base.url_encode64(id, padding: false),
        "records" => Base.encode64(Objects.account_log_batch(id))
      }
    end)
    |> JSON.encode!()
  end

  defp build_proof_rows(workspace, local_removed, entries_batch, accounts_json, expires_at, now) do
    Enum.map(local_removed, fn acct ->
      %{
        id: Ecto.UUID.bingenerate(),
        workspace: workspace,
        account: acct,
        entries_batch: entries_batch,
        accounts_json: accounts_json,
        expires_at: expires_at,
        inserted_at: now,
        updated_at: now
      }
    end)
  end

  defp purge_local_workspace_state(workspace) do
    from(p in "workspace_federation_peers", where: p.workspace == ^workspace)
    |> Repo.delete_all()

    Refmd.Federation.State.invalidate_cached_peers(workspace)
    Refmd.Sync.Retention.purge_workspace(workspace)
  end
end
