defmodule RefmdWeb.PrincipalLogs do
  @moduledoc """
  The account log records of a workspace's principals, which its members and
  guests need to verify signers (`docs/sync.md`, sections 4.3 and 9.3): served
  on request, and pushed as `account_records` events when a log grows.
  """

  import Phoenix.Channel, only: [push: 3]
  import Phoenix.Socket, only: [assign: 3]

  alias Refmd.Sync.{Codec, Objects}

  @doc "The accounts that the workspace's entries name."
  defdelegate principals(workspace), to: Objects, as: :workspace_principals

  @doc """
  Follows the logs of `accounts` from the records that exist now; later
  records are pushed by `updated/2`.
  """
  def follow(socket, accounts) do
    counts = Map.get(socket.assigns, :record_counts, %{})
    new = Enum.reject(accounts, &Map.has_key?(counts, &1))

    Enum.each(
      new,
      &Phoenix.PubSub.subscribe(Refmd.PubSub, Refmd.Sync.Memberships.account_log_topic(&1))
    )

    assign(
      socket,
      :record_counts,
      Map.merge(counts, Map.new(new, &{&1, Objects.account_record_count(&1)}))
    )
  end

  @doc "Pushes the records of a followed account stored since it was followed."
  def updated(socket, account) do
    case Map.get(socket.assigns, :record_counts, %{}) do
      %{^account => count} = counts ->
        records = Objects.account_records(account, count)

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
    if Objects.workspace_principal?(workspace, account) do
      {:reply, {:ok, {:binary, Codec.encode_batch(Objects.account_records(account, from), true)}},
       socket}
    else
      {:reply, {:error, %{reason: "forbidden"}}, socket}
    end
  end
end
