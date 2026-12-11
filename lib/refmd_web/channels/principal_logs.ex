defmodule RefmdWeb.PrincipalLogs do
  @moduledoc """
  The account log records of a workspace's principals, which its members and
  guests need to verify signers (`docs/sync.md`, sections 4.3 and 9.3): served
  on request, and pushed as `account_records` events when a log grows.
  """

  import Ecto.Query
  import Phoenix.Channel, only: [push: 3]
  import Phoenix.Socket, only: [assign: 3]

  alias Refmd.Repo
  alias Refmd.Sync.{Codec, ObjectType}

  require ObjectType

  @doc "Whether an entry of the workspace names `account`."
  def principal?(workspace, account) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
      where:
        o.object_type == ^ObjectType.authorization_entry() and
          fragment("? = ANY(?)", ^account, o.account_ids),
      select: 1,
      limit: 1
    )
    |> Repo.exists?()
  end

  @doc "The accounts that the workspace's entries name."
  def principals(workspace) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace,
      where: o.object_type == ^ObjectType.authorization_entry(),
      select: o.account_ids
    )
    |> Repo.all()
    |> List.flatten()
    |> Enum.uniq()
  end

  @doc """
  Follows the logs of `accounts` from the records that exist now; later
  records are pushed by `updated/2`.
  """
  def follow(socket, accounts) do
    counts = Map.get(socket.assigns, :record_counts, %{})
    new = Enum.reject(accounts, &Map.has_key?(counts, &1))
    Enum.each(new, &Phoenix.PubSub.subscribe(Refmd.PubSub, "account_log:" <> &1))
    assign(socket, :record_counts, Map.merge(counts, Map.new(new, &{&1, count(&1)})))
  end

  @doc "Pushes the records of a followed account stored since it was followed."
  def updated(socket, account) do
    case Map.get(socket.assigns, :record_counts, %{}) do
      %{^account => count} = counts ->
        records = records(account, count)

        if records != [] do
          push(socket, "account_records", {:binary, Codec.encode_batch(records, true)})
        end

        assign(socket, :record_counts, Map.put(counts, account, count + length(records)))

      _ ->
        socket
    end
  end

  @doc "Replies to an `account_records` request for a principal of the workspace."
  def reply(socket, workspace, account, from) do
    if principal?(workspace, account) do
      {:reply, {:ok, {:binary, Codec.encode_batch(records(account, from), true)}}, socket}
    else
      {:reply, {:error, %{reason: "forbidden"}}, socket}
    end
  end

  defp count(account) do
    from(o in "objects",
      where:
        o.scope_kind == "account" and o.scope_id == ^account and
          o.object_type == ^ObjectType.account_record(),
      select: count()
    )
    |> Repo.one()
  end

  # The records from sequence number `from` on, in order.
  defp records(account, from) do
    from(o in "objects",
      where:
        o.scope_kind == "account" and o.scope_id == ^account and
          o.object_type == ^ObjectType.account_record(),
      order_by: o.position,
      offset: ^from,
      select: {o.position, o.stored_at, o.object_type, o.bytes}
    )
    |> Repo.all()
    |> Enum.map(fn {position, stored, type, bytes} ->
      {position, DateTime.to_unix(DateTime.from_naive!(stored, "Etc/UTC"), :millisecond), type,
       bytes}
    end)
  end
end
