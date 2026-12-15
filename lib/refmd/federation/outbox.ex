defmodule Refmd.Federation.Outbox do
  @moduledoc """
  Persistent S2S transaction delivery queue (`federation_outbox`) executed on
  Oban's `:federation` queue.

  - **Priority 0**: `AccountRecord` updates (especially `DeviceRevocation` /
    `Authority`), pushed immediately to every peer homeserver sharing a
    workspace with the account so snapshot-laundering windows stay minimal.
  - **Priority 10**: Workspace objects (authorization entries, keys, content,
    trash/purge events), fanned out full-mesh to `workspace_federation_peers`
    excluding `origin_server` to prevent echo loops.
  """

  use Oban.Worker, queue: :federation, max_attempts: 8

  import Ecto.Query

  alias Refmd.Federation.{Config, HttpClient}
  alias Refmd.Repo

  @priority_account_record 0
  @priority_workspace_object 10

  @doc """
  Enqueues workspace objects to every federated peer except `origin_server`.
  `extra_peers` may carry peers that were just removed by an authorization entry
  in this batch so they still receive the `RemoveMember` entry (`design_spec.md` §3.4).
  """
  @spec enqueue_workspace_objects(
          binary(),
          [{non_neg_integer(), binary()}],
          String.t() | nil,
          [String.t()]
        ) :: :ok
  def enqueue_workspace_objects(workspace, objects, origin_server \\ nil, extra_peers \\ [])

  def enqueue_workspace_objects(_workspace, [], _origin_server, _extra_peers), do: :ok

  def enqueue_workspace_objects(<<_::128>> = workspace, objects, origin_server, extra_peers)
      when is_list(objects) and is_list(extra_peers) do
    if Config.enabled?() do
      self_server = Config.server_name()

      db_peers =
        from(p in "workspace_federation_peers",
          where: p.workspace == ^workspace,
          select: p.server_name
        )
        |> Repo.all()

      peers =
        (db_peers ++ extra_peers)
        |> Enum.uniq()
        |> Enum.reject(&(&1 == self_server or &1 == origin_server))
        |> Enum.filter(&Config.peer_allowed?/1)

      if peers != [] do
        encoded_objects =
          Enum.map(objects, fn {type, bytes} ->
            %{"type" => type, "bytes" => Base.encode64(bytes)}
          end)

        payload =
          Jason.encode!(%{
            "workspace" => Base.url_encode64(workspace, padding: false),
            "objects" => encoded_objects,
            "account_records" => []
          })

        Enum.each(peers, fn dest ->
          enqueue_txn(dest, @priority_workspace_object, workspace, payload)
        end)
      end
    end

    :ok
  end

  @doc """
  Priority-lane push of verified `AccountRecord` objects for `account` to every
  remote homeserver sharing any workspace with `account` (excluding `origin_server`).
  """
  @spec enqueue_account_records(binary(), [binary()], String.t() | nil) :: :ok
  def enqueue_account_records(account, records, origin_server \\ nil)
  def enqueue_account_records(_account, [], _origin_server), do: :ok

  def enqueue_account_records(<<_::128>> = account, records, origin_server)
      when is_list(records) do
    if Config.enabled?() do
      self_server = Config.server_name()

      workspaces =
        from(o in "objects",
          where:
            o.scope_kind == "workspace" and
              o.object_type in [16, 32] and
              fragment("? = ANY(?)", ^account, o.account_ids),
          distinct: true,
          select: o.scope_id
        )
        |> Repo.all()

      peers =
        if workspaces == [] do
          []
        else
          from(p in "workspace_federation_peers",
            where: p.workspace in ^workspaces,
            distinct: true,
            select: p.server_name
          )
          |> Repo.all()
          |> Enum.reject(&(&1 == self_server or &1 == origin_server))
          |> Enum.filter(&Config.peer_allowed?/1)
        end

      if peers != [] do
        payload =
          Jason.encode!(%{
            "workspace" => nil,
            "objects" => [],
            "account_records" => [
              %{
                "account" => Base.url_encode64(account, padding: false),
                "records" => Enum.map(records, &Base.encode64/1)
              }
            ]
          })

        Enum.each(peers, fn dest ->
          enqueue_txn(dest, @priority_account_record, nil, payload)
        end)
      end
    end

    :ok
  end

  @doc "Persists one outbox transaction row and schedules an Oban delivery job."
  @spec enqueue_txn(String.t(), integer(), binary() | nil, binary()) :: :ok
  def enqueue_txn(destination, priority, workspace, payload)
      when is_binary(destination) and is_binary(payload) do
    txn_id = Base.url_encode64(:crypto.strong_rand_bytes(16), padding: false)
    now = DateTime.utc_now()

    {_, [%{id: outbox_id}]} =
      Repo.insert_all(
        "federation_outbox",
        [
          %{
            destination: destination,
            txn_id: txn_id,
            priority: priority,
            workspace: workspace,
            payload: payload,
            attempts: 0,
            next_attempt_at: now,
            inserted_at: now,
            updated_at: now
          }
        ],
        returning: [:id]
      )

    %{"outbox_id" => outbox_id}
    |> new(priority: min(max(priority, 0), 3))
    |> Oban.insert()

    :ok
  end

  @impl Oban.Worker
  def perform(%Oban.Job{args: %{"outbox_id" => outbox_id}, attempt: attempt, max_attempts: max}) do
    case deliver_by_id(outbox_id) do
      :ok ->
        :ok

      {:error, _} = err ->
        if attempt >= max do
          from(o in "federation_outbox", where: o.id == ^outbox_id) |> Repo.delete_all()
        end

        err
    end
  end

  @doc "Synchronously attempts to deliver a single `federation_outbox` row (also used by tests)."
  @spec deliver_by_id(integer()) :: :ok | {:error, term()}
  def deliver_by_id(outbox_id) do
    row =
      Repo.one(
        from(o in "federation_outbox",
          where: o.id == ^outbox_id,
          select: %{
            id: o.id,
            destination: o.destination,
            txn_id: o.txn_id,
            payload: o.payload,
            attempts: o.attempts
          }
        )
      )

    case row do
      nil ->
        :ok

      %{destination: dest, txn_id: txn_id, payload: payload, attempts: attempts} ->
        path = "/_refmd/federation/v1/transactions/#{URI.encode_www_form(txn_id)}"

        case HttpClient.signed_request(:put, dest, path, payload,
               deadline_ms: 10_000,
               body_limit: 256 * 1024
             ) do
          {:ok, %{status: status}} when status in 200..299 ->
            from(o in "federation_outbox", where: o.id == ^outbox_id) |> Repo.delete_all()
            :ok

          {:ok, %{status: status}} when status in [400, 403, 404, 413, 422] ->
            # Permanent rejection (e.g. peer left workspace): drop outbox item.
            from(o in "federation_outbox", where: o.id == ^outbox_id) |> Repo.delete_all()
            :ok

          other ->
            next_attempts = attempts + 1
            backoff_sec = min(3600, Integer.pow(2, min(next_attempts, 10)) * 5)
            next_at = DateTime.add(DateTime.utc_now(), backoff_sec, :second)

            from(o in "federation_outbox", where: o.id == ^outbox_id)
            |> Repo.update_all(
              set: [
                attempts: next_attempts,
                next_attempt_at: next_at,
                last_error: inspect(other),
                updated_at: DateTime.utc_now()
              ]
            )

            {:error, other}
        end
    end
  end
end
