defmodule Refmd.Sync.Quotas do
  @moduledoc """
  Storage quotas per workspace and per account (`docs/sync.md`, section 13).

  A workspace's usage is the bytes of its retained objects and attachment
  chunks. An account's usage is that of its account scope and of every
  workspace it created. Quotas are configured with
  `config :refmd, Refmd.Sync.Quotas, workspace_bytes: n, account_bytes: n`;
  an unset quota is unlimited.
  """

  import Ecto.Query

  alias Refmd.Repo

  defp limit(name), do: Application.get_env(:refmd, __MODULE__, [])[name]

  @doc """
  Checks that `added` more bytes fit in a scope. `creator` names the account
  that creates a workspace that has no recorded creator yet.
  """
  @spec check(:account | :workspace, binary(), non_neg_integer(), binary() | nil) ::
          :ok | {:error, :quota}
  def check(kind, id, added, creator \\ nil) do
    owner = if kind == :account, do: id, else: workspace_creator(id) || creator

    cond do
      kind == :workspace and over?(limit(:workspace_bytes), workspace_usage(id) + added) ->
        {:error, :quota}

      owner != nil and over?(limit(:account_bytes), account_usage(owner) + added) ->
        {:error, :quota}

      true ->
        :ok
    end
  end

  defp over?(nil, _usage), do: false
  defp over?(limit, usage), do: usage > limit

  @doc "Configured quota limits map (`workspace_bytes`, `account_bytes`)."
  def limits do
    %{
      workspace_bytes: limit(:workspace_bytes),
      account_bytes: limit(:account_bytes)
    }
  end

  @doc "The account to which `workspace`'s storage quota is currently attributed."
  @spec workspace_creator(binary()) :: binary() | nil
  def workspace_creator(workspace) do
    Repo.one(
      from(s in "scopes",
        where: s.kind == "workspace" and s.scope_id == ^workspace,
        select: s.creator
      )
    )
  end

  @doc """
  Ensures `workspace`'s quota attribution (`scopes.creator`) belongs to one of
  its active `owners`. When the previous creator leaves, is demoted, or
  transfers ownership, quota attribution transfers deterministically to a
  remaining owner.
  """
  @spec sync_creator(binary(), [binary()]) :: :ok
  def sync_creator(_workspace, []), do: :ok

  def sync_creator(workspace, owners) when is_list(owners) do
    current = workspace_creator(workspace)

    if current == nil or current not in owners do
      reassign_creator(workspace, Enum.min(owners))
    else
      :ok
    end
  end

  @doc "Active workspaces whose storage quota is currently attributed to `account`."
  @spec workspaces_attributed_to(binary()) :: [binary()]
  def workspaces_attributed_to(account) when is_binary(account) do
    from(s in "scopes",
      where: s.kind == "workspace" and s.creator == ^account and is_nil(s.deleted_at),
      select: s.scope_id
    )
    |> Repo.all()
  end

  @doc "Lists every scope with its stored bytes, creator, and deletion timestamp."
  def list_scopes do
    from(s in "scopes",
      order_by: [desc: s.bytes],
      select: {s.kind, s.scope_id, s.bytes, s.creator, s.deleted_at}
    )
    |> Repo.all()
  end

  @doc "Explicitly sets the account to which `workspace`'s quota is attributed."
  @spec reassign_creator(binary(), binary() | nil) :: :ok
  def reassign_creator(workspace, new_creator) do
    reassign_creators([{workspace, new_creator}])
  end

  @doc "Batch-updates `scopes.creator` grouped by target creator account."
  @spec reassign_creators([{binary(), binary() | nil}]) :: :ok
  def reassign_creators([]), do: :ok

  def reassign_creators(assignments) when is_list(assignments) do
    assignments
    |> Enum.group_by(&elem(&1, 1), &elem(&1, 0))
    |> Enum.each(fn {new_creator, workspaces} ->
      from(s in "scopes",
        where: s.kind == "workspace" and s.scope_id in ^Enum.uniq(workspaces)
      )
      |> Repo.update_all(set: [creator: new_creator])
    end)

    :ok
  end

  @doc "The bytes a workspace stores."
  def workspace_usage(workspace) do
    objects =
      Repo.one(
        from(s in "scopes",
          where: s.kind == "workspace" and s.scope_id == ^workspace,
          select: s.bytes
        )
      ) || 0

    objects + chunk_bytes([workspace])
  end

  @doc "The bytes an account stores in its account scope and its active workspaces."
  def account_usage(account) do
    scopes =
      from(s in "scopes",
        where:
          (s.kind == "account" and s.scope_id == ^account) or
            (s.kind == "workspace" and s.creator == ^account and is_nil(s.deleted_at)),
        select: {s.kind, s.scope_id, s.bytes}
      )
      |> Repo.all()

    workspaces = for {"workspace", id, _} <- scopes, do: id
    Enum.sum(for {_, _, bytes} <- scopes, do: bytes) + chunk_bytes(workspaces)
  end

  @doc """
  Batch-fetches `{bytes_used, creator}` for `workspaces` in at most 2 SQL
  queries (`scopes` + `attachment_chunks`), avoiding N+1 queries.
  """
  @spec workspaces_usage_and_creators([binary()]) ::
          %{optional(binary()) => %{bytes_used: non_neg_integer(), creator: binary() | nil}}
  def workspaces_usage_and_creators([]), do: %{}

  def workspaces_usage_and_creators(workspaces) when is_list(workspaces) do
    scope_rows =
      from(s in "scopes",
        where: s.kind == "workspace" and s.scope_id in ^workspaces,
        select: {s.scope_id, s.bytes, s.creator}
      )
      |> Repo.all()
      |> Map.new(fn {id, bytes, creator} -> {id, {bytes || 0, creator}} end)

    chunks = chunk_bytes_by_workspace(workspaces)

    Map.new(workspaces, fn ws ->
      {obj_bytes, creator} = Map.get(scope_rows, ws, {0, nil})
      {ws, %{bytes_used: obj_bytes + Map.get(chunks, ws, 0), creator: creator}}
    end)
  end

  @doc "Batch-fetches attachment chunk bytes keyed by workspace ID (avoids N+1 queries)."
  @spec chunk_bytes_by_workspace([binary()]) :: %{optional(binary()) => non_neg_integer()}
  def chunk_bytes_by_workspace([]), do: %{}

  def chunk_bytes_by_workspace(workspaces) do
    from(c in "attachment_chunks",
      where: c.workspace in ^workspaces,
      group_by: c.workspace,
      select: {c.workspace, type(coalesce(sum(c.size), 0), :integer)}
    )
    |> Repo.all()
    |> Map.new()
  end

  defp chunk_bytes([]), do: 0

  defp chunk_bytes(workspaces) do
    Repo.one(
      from(c in "attachment_chunks",
        where: c.workspace in ^workspaces,
        select: type(coalesce(sum(c.size), 0), :integer)
      )
    ) ||
      0
  end

  @doc "Decrements a scope's stored bytes counter in O(1), clamped at 0."
  @spec decrement_scope(:account | :workspace | String.t(), binary(), non_neg_integer()) :: :ok
  def decrement_scope(_kind, _scope_id, reclaimed) when reclaimed <= 0, do: :ok

  def decrement_scope(kind, scope_id, reclaimed) when is_integer(reclaimed) and reclaimed > 0 do
    Repo.query!(
      """
      UPDATE scopes
      SET bytes = GREATEST(0, bytes - $3)
      WHERE kind = $1 AND scope_id = $2
      """,
      [to_string(kind), scope_id, reclaimed]
    )

    :ok
  end

  @doc "Recounts the stored bytes of one scope."
  def recount_scope(kind, scope_id) do
    Repo.query!(
      """
      UPDATE scopes SET bytes = coalesce((
        SELECT sum(octet_length(o.bytes)) FROM objects o
        WHERE o.scope_kind = scopes.kind AND o.scope_id = scopes.scope_id
      ), 0)
      WHERE kind = $1 AND scope_id = $2
      """,
      [to_string(kind), scope_id]
    )

    :ok
  end

  @doc "Recounts the stored bytes of every scope, after deletions."
  def recount do
    Repo.query!("""
    UPDATE scopes SET bytes = coalesce((
      SELECT sum(octet_length(o.bytes)) FROM objects o
      WHERE o.scope_kind = scopes.kind AND o.scope_id = scopes.scope_id
    ), 0)
    """)

    :ok
  end
end
