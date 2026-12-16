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
    still_no_local? =
      case Scopes.view(:workspace, workspace) do
        {:ok, view} when view != nil ->
          state = Protocol.federated_workspace_view_state(view)
          member_ids = Enum.map(state.members, &elem(&1, 0))

          not state.deleted and
            not (member_ids != [] and
                   from(u in Refmd.Accounts.User,
                     where: u.account_id in ^member_ids and is_nil(u.disabled_at),
                     select: 1,
                     limit: 1
                   )
                   |> Repo.exists?())

        _ ->
          false
      end

    if still_no_local? do
      expires_at = DateTime.add(DateTime.utc_now(), @proof_ttl_days * 86_400, :second)
      now = DateTime.utc_now()
      auth_entries = Objects.workspace_auth_entries(workspace)

      account_ids =
        auth_entries
        |> Enum.flat_map(fn {_, _, _, _, ids} -> ids || [] end)
        |> Enum.uniq()

      local_removed =
        if account_ids == [] do
          []
        else
          from(u in Refmd.Accounts.User,
            where: u.account_id in ^account_ids,
            select: u.account_id
          )
          |> Repo.all()
        end

      if auth_entries != [] and local_removed != [] do
        entries_batch =
          auth_entries
          |> Enum.map(fn {pos, stored, type, bytes, _} ->
            {pos, Objects.to_unix_ms(stored), type, bytes}
          end)
          |> Codec.encode_batch(true)

        accounts_json =
          account_ids
          |> Enum.map(fn id ->
            %{
              "account" => Base.url_encode64(id, padding: false),
              "records" => Base.encode64(Objects.account_log_batch(id))
            }
          end)
          |> Jason.encode!()

        rows =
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

        Repo.insert_all("removed_workspace_proofs", rows,
          on_conflict: {:replace, [:entries_batch, :accounts_json, :expires_at, :updated_at]},
          conflict_target: [:workspace, :account]
        )
      end

      from(p in "workspace_federation_peers", where: p.workspace == ^workspace)
      |> Repo.delete_all()

      Refmd.Federation.State.invalidate_cached_peers(workspace)
      Refmd.Sync.Retention.purge_workspace(workspace)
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
        case Jason.decode(accounts_json) do
          {:ok, accounts} when is_list(accounts) ->
            %{entries: entries_batch, accounts: accounts}

          _ ->
            nil
        end

      nil ->
        nil
    end
  end
end
