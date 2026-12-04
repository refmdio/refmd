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

  defp workspace_creator(workspace) do
    Repo.one(
      from(s in "scopes",
        where: s.kind == "workspace" and s.scope_id == ^workspace,
        select: s.creator
      )
    )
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

  @doc "The bytes an account stores in its account scope and its workspaces."
  def account_usage(account) do
    scopes =
      from(s in "scopes",
        where:
          (s.kind == "account" and s.scope_id == ^account) or
            (s.kind == "workspace" and s.creator == ^account),
        select: {s.kind, s.scope_id, s.bytes}
      )
      |> Repo.all()

    workspaces = for {"workspace", id, _} <- scopes, do: id
    Enum.sum(for {_, _, bytes} <- scopes, do: bytes) + chunk_bytes(workspaces)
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
