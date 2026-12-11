defmodule Refmd.Sync.Removal do
  @moduledoc """
  What a former member's device learns when it joins a workspace it was
  removed from (`docs/sync.md`, section 4.1): the authorization log entries
  from its cursor up to and including the entry that removed its account,
  and the records of the accounts those entries name, so that the device can
  verify the removal from the state it holds and delete its data
  (`docs/storage.md`, section 7).

  Nothing is returned unless the account was a member in the state after the
  device's cursor: a device that was never a member, or that asks from a
  position where its account was not one, learns nothing. Entries only:
  no keys, content, deliveries, or other objects.
  """

  import Ecto.Query
  alias Refmd.Protocol
  alias Refmd.Repo
  alias Refmd.Sync.{Codec, ObjectType, Scopes}

  require ObjectType

  @doc """
  The removal of `account` from `workspace` after position `cursor`, as
  `{entries, accounts}`: an encoded `ObjectBatch` of the entries, and the
  records of the accounts they name, each `{account, ObjectBatch}`. `nil`
  when there is none to tell.
  """
  @spec after_cursor(binary(), binary(), non_neg_integer()) ::
          {binary(), [{binary(), binary()}]} | nil
  def after_cursor(_workspace, _account, 0), do: nil

  def after_cursor(workspace, account, cursor) do
    if named?(workspace, account) do
      replay(workspace, account, cursor)
    end
  end

  # Whether any authorization entry of the workspace names the account,
  # as author or target; otherwise it was never a member.
  defp named?(workspace, account) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
      where: o.object_type == ^ObjectType.authorization_entry() and ^account in o.account_ids,
      select: 1,
      limit: 1
    )
    |> Repo.exists?()
  end

  defp replay(workspace, account, cursor) do
    state_types = ObjectType.workspace_state_types()

    objects =
      from(o in "objects",
        where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
        where: o.object_type in ^state_types,
        order_by: o.position,
        select: {o.position, o.stored_at, o.object_type, o.bytes, o.account_ids}
      )
      |> Repo.all()

    accounts =
      objects
      |> Enum.flat_map(fn {_, _, _, _, ids} -> ids || [] end)
      |> Enum.uniq()
      |> Enum.flat_map(fn id ->
        case Scopes.view(:account, id) do
          {:ok, view} when view != nil -> [view]
          _ -> []
        end
      end)

    objects
    |> Enum.reduce_while({nil, false, []}, fn {position, stored, type, bytes, ids}, acc ->
      step(acc, account, cursor, {position, stored, type, bytes, ids}, accounts)
    end)
    |> case do
      {:removed, tail} -> answer(Enum.reverse(tail))
      _ -> nil
    end
  end

  # Applies one stored object; tracks whether the account was a member at
  # the cursor, and collects the entries after it until one removes it.
  defp step(
         {nil, _, _},
         account,
         cursor,
         {position, stored, ObjectType.authorization_entry(), bytes, ids},
         accounts
       ) do
    case Protocol.workspace_view_create(
           Codec.encode_object({ObjectType.authorization_entry(), bytes}),
           accounts
         ) do
      {:ok, view} ->
        after_apply({view, false, []}, account, cursor, {position, stored, bytes, ids})

      _ ->
        {:halt, :invalid}
    end
  end

  defp step({nil, _, _}, _account, _cursor, _object, _accounts), do: {:halt, :invalid}

  defp step(
         {view, member?, tail},
         account,
         cursor,
         {position, stored, type, bytes, ids},
         _accounts
       ) do
    case Protocol.workspace_view_apply(view, Codec.encode_submission([{type, bytes}])) do
      {:ok, _} when type == ObjectType.authorization_entry() ->
        after_apply({view, member?, tail}, account, cursor, {position, stored, bytes, ids})

      {:ok, _} ->
        {:cont, {view, member?, tail}}

      _ ->
        {:halt, :invalid}
    end
  end

  defp after_apply({view, member?, tail}, account, cursor, {position, stored, bytes, ids}) do
    now? = member?(view, account)

    cond do
      position <= cursor ->
        {:cont, {view, now?, tail}}

      # The account was not a member at the cursor: nothing to tell.
      not member? and tail == [] ->
        {:halt, :outsider}

      now? ->
        {:cont, {view, member?, [{position, stored, bytes, ids} | tail]}}

      true ->
        {:halt, {:removed, [{position, stored, bytes, ids} | tail]}}
    end
  end

  defp member?(view, account) do
    view
    |> Protocol.workspace_view_state()
    |> Map.fetch!(:members)
    |> Enum.any?(fn {member, _role, _permissions} -> member == account end)
  end

  defp answer(tail) do
    entries =
      Codec.encode_batch(
        Enum.map(tail, fn {position, stored, bytes, _} ->
          {position, milliseconds(stored), ObjectType.authorization_entry(), bytes}
        end),
        true
      )

    accounts =
      tail
      |> Enum.flat_map(fn {_, _, _, ids} -> ids || [] end)
      |> Enum.uniq()
      |> Enum.map(&{&1, Codec.encode_batch(records(&1), true)})

    {entries, accounts}
  end

  defp records(account) do
    from(o in "objects",
      where:
        o.scope_kind == "account" and o.scope_id == ^account and
          o.object_type == ^ObjectType.account_record(),
      order_by: o.position,
      select: {o.position, o.stored_at, o.object_type, o.bytes}
    )
    |> Repo.all()
    |> Enum.map(fn {position, stored, type, bytes} ->
      {position, milliseconds(stored), type, bytes}
    end)
  end

  defp milliseconds(%NaiveDateTime{} = stored),
    do: DateTime.to_unix(DateTime.from_naive!(stored, "Etc/UTC"), :millisecond)

  defp milliseconds(%DateTime{} = stored), do: DateTime.to_unix(stored, :millisecond)
  defp milliseconds(stored) when is_integer(stored), do: stored
end
