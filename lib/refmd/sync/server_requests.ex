defmodule Refmd.Sync.ServerRequests do
  @moduledoc """
  Requests for what only the server can do — moving a resource to the trash,
  restoring or purging it, and publishing or withdrawing a publication — each
  signed by a device (wire format, section 8.8). The core accepts a request
  only from a device valid in the latest states that holds the operation's
  permission within its scope, within five minutes of its creation; the server
  then accepts each request once.
  """

  import Ecto.Query

  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.Scopes

  @operations %{1 => :trash, 2 => :restore, 3 => :purge, 4 => :publish, 5 => :withdraw}
  @replay_ms 10 * 60 * 1000

  @typedoc "An accepted request."
  @type accepted :: %{
          workspace: binary(),
          resource: binary(),
          operation: atom(),
          account: binary(),
          content: binary()
        }

  @doc """
  Accepts an encoded `ServerRequest` for one of `operations`, at most once.
  `check` inspects the accepted request before it counts as used, for
  example its content hash.
  """
  @spec accept(binary(), [atom()], (accepted() -> :ok | {:error, atom()})) ::
          {:ok, accepted()} | {:error, atom()}
  def accept(request, operations, check \\ fn _ -> :ok end)

  def accept(
        <<workspace::binary-size(16), resource::binary-size(16), operation::16, _created::64,
          content::binary-size(48), _::binary>> = request,
        operations,
        check
      ) do
    with {:ok, operation} <- operation(operation, operations),
         {:ok, view} when view != nil <- Scopes.view(:workspace, workspace),
         {:ok, account, hash} <-
           Protocol.federated_workspace_view_accept_server_request(
             view,
             request,
             Refmd.Clock.now_ms()
           ),
         accepted = %{
           workspace: workspace,
           resource: resource,
           operation: operation,
           account: account,
           content: content
         },
         :ok <- check.(accepted),
         :ok <- record_once(hash) do
      {:ok, accepted}
    else
      {:ok, nil} -> {:error, :forbidden}
      {:error, reason} -> {:error, reason}
      _ -> {:error, :invalid}
    end
  end

  def accept(_request, _operations, _check), do: {:error, :invalid}

  defp operation(value, operations) do
    case Map.fetch(@operations, value) do
      {:ok, operation} ->
        if operation in operations, do: {:ok, operation}, else: {:error, :invalid}

      :error ->
        {:error, :invalid}
    end
  end

  @doc """
  Records a request/renewal hash for replay protection; returns `:ok` the first
  time and `{:error, :replayed}` if seen within the replay window.
  """
  @spec record_once(binary()) :: :ok | {:error, :replayed}
  def record_once(hash) do
    now = DateTime.utc_now()
    cutoff = DateTime.add(now, -@replay_ms, :millisecond)
    from(r in "server_requests", where: r.accepted_at < ^cutoff) |> Repo.delete_all()

    case Repo.insert_all("server_requests", [%{hash: hash, accepted_at: now}],
           on_conflict: :nothing
         ) do
      {1, _} -> :ok
      {0, _} -> {:error, :replayed}
    end
  end
end
