defmodule Refmd.Federation.Invites do
  @moduledoc """
  Two-stage consent-first federated invitations.

  - **Stage 1 (`send_invite` / `receive_invite`)**: Off-DAG signed
    `FederatedInvite` verified against the inviter's account log and workspace
    authorization state, delivered to the invitee's homeserver and held in
    `federated_invites` without mutating the workspace DAG or replicating any
    workspace data.
  - **Stage 2 (`decline` / `accept`)**:
    - Declining marks the local invite declined with zero outbound S2S leak.
    - Accepting submits the invitee's signed `AuthorizationEntryV2::AcceptInvite`
      to the inviter's homeserver (`POST /_refmd/federation/v1/workspaces/:ws/join`),
      which validates and applies it, returns initial workspace state +
      participating peers + account logs, and registers both servers as peers.
  """

  import Ecto.Query

  alias Refmd.Federation.{Accounts, Config, HttpClient, Sync}
  alias Refmd.{Protocol, Repo}
  alias Refmd.Sync.{Codec, ObjectType, Scopes}

  require ObjectType

  @max_pending_invites_per_user 200
  @max_pending_invites_per_origin 10

  @doc "PubSub topic notifying an account's channels of new/updated federated invites."
  def topic(account), do: "federated_invites:" <> Base.url_encode64(account, padding: false)

  @doc """
  Stage 1 (Sender side): Verifies `raw_invite` against the local workspace view
  and inviter's account view, then delivers it to `invitee_server` (or stores
  locally if `invitee_server` is this server).
  """
  @spec send_invite(binary(), binary(), String.t(), binary()) ::
          {:ok, map()} | {:error, atom() | term()}
  def send_invite(inviter_account, workspace, invitee_server, raw_invite)
      when is_binary(inviter_account) and is_binary(workspace) and is_binary(invitee_server) and
             is_binary(raw_invite) do
    target_server = String.downcase(String.trim(invitee_server))
    now_ms = Refmd.Clock.now_ms()

    with {:ok, ws_view} when ws_view != nil <- Scopes.view(:workspace, workspace),
         {:ok, inviter_view} when inviter_view != nil <- Scopes.view(:account, inviter_account),
         {:ok, verified} <-
           Protocol.federated_workspace_view_verify_invite(
             ws_view,
             raw_invite,
             inviter_view,
             now_ms
           ),
         true <- verified.workspace == workspace and verified.inviter_account == inviter_account do
      if target_server == Config.server_name() do
        with {:ok, _local_invitee} <- Refmd.Accounts.get_user_by_account(verified.invitee_account),
             :ok <-
               verify_invitee_fingerprint(verified.invitee_account, verified.invitee_fingerprint) do
          store_received_invite(Config.server_name(), verified, raw_invite)
        else
          _ -> {:error, :not_found}
        end
      else
        if not Config.enabled?() or not Config.peer_allowed?(target_server) do
          {:error, :forbidden}
        else
          deliver_remote_invite(target_server, workspace, inviter_account, raw_invite, verified)
        end
      end
    else
      {:ok, nil} -> {:error, :forbidden}
      false -> {:error, :forbidden}
      {:error, reason} -> {:error, reason}
    end
  end

  defp deliver_remote_invite(target_server, workspace, inviter_account, raw_invite, verified) do
    ws_b64 = Base.url_encode64(workspace, padding: false)
    path = "/_refmd/federation/v1/invites/#{ws_b64}"

    payload =
      Jason.encode!(%{
        invite: Base.encode64(raw_invite),
        inviter_account: Base.url_encode64(inviter_account, padding: false),
        inviter_records: Accounts.export_account_records_b64(inviter_account)
      })

    case HttpClient.signed_request(:post, target_server, path, payload,
           deadline_ms: 5_000,
           body_limit: 64 * 1024
         ) do
      {:ok, %{status: status}} when status in 200..299 ->
        {:ok, verified}

      {:ok, %{status: 404}} ->
        {:error, :not_found}

      {:ok, %{status: 429}} ->
        {:error, :rate_limited}

      {:ok, %{status: status}} ->
        {:error, {:remote_rejected, status}}

      {:error, reason} ->
        {:error, reason}
    end
  end

  @doc """
  Stage 1 (Receiver side): Handles inbound `POST /_refmd/federation/v1/invites/:workspace`.
  Verifies inviter is non-local, verifies inviter's account log in memory BEFORE
  persisting, checks `origin_server` against verified `HomeServerRecord` (if set),
  confirms invitee is a local user with matching identity fingerprint, enforces
  per-origin + per-user unexpired pending caps, and stores as `pending` with
  zero DAG side effects.
  """
  @spec receive_invite(String.t(), binary(), map()) :: {:ok, map()} | {:error, atom()}
  def receive_invite(origin_server, workspace, %{
        "invite" => invite_b64,
        "inviter_account" => inviter_b64,
        "inviter_records" => records_b64
      })
      when is_binary(invite_b64) and is_binary(inviter_b64) and is_list(records_b64) do
    now_ms = Refmd.Clock.now_ms()

    with {:ok, raw_invite} <- Base.decode64(invite_b64),
         {:ok, <<_::128>> = inviter_account} <- Base.url_decode64(inviter_b64, padding: false),
         false <- Accounts.local_account?(inviter_account),
         {:ok, records} <- decode_b64_list(records_b64),
         {:ok, temp_inviter_view} <- build_temp_account_view(inviter_account, records),
         :ok <- check_origin_matches_home_server(temp_inviter_view, origin_server),
         {:ok, verified} <-
           Protocol.federated_invite_verify(raw_invite, temp_inviter_view, now_ms),
         true <- verified.workspace == workspace and verified.inviter_account == inviter_account,
         {:ok, _local_user} <- Refmd.Accounts.get_user_by_account(verified.invitee_account),
         :ok <- verify_invitee_fingerprint(verified.invitee_account, verified.invitee_fingerprint),
         :ok <- check_pending_caps(verified.invitee_account, origin_server),
         :ok <- Accounts.ingest_account_records(inviter_account, records, origin_server) do
      if verified_hs = Protocol.account_view_home_server(temp_inviter_view) do
        _ = Accounts.upsert_remote_account(inviter_account, verified_hs)
      end

      store_received_invite(origin_server, verified, raw_invite)
    else
      {:error, :not_found} -> {:error, :not_found}
      {:error, :rate_limited} -> {:error, :rate_limited}
      _ -> {:error, :invalid}
    end
  end

  def receive_invite(_origin, _workspace, _params), do: {:error, :invalid}

  defp build_temp_account_view(account, records) do
    view = Protocol.account_view_new(account)

    if records == [] do
      case Scopes.view(:account, account) do
        {:ok, existing} when existing != nil -> {:ok, existing}
        _ -> {:error, :invalid}
      end
    else
      objects = Enum.map(records, &{ObjectType.account_record(), &1})

      case Protocol.account_view_apply(view, Codec.encode_submission(objects)) do
        {:ok, _} -> {:ok, view}
        _ -> {:error, :invalid}
      end
    end
  end

  defp check_origin_matches_home_server(inviter_view, origin_server) do
    case Protocol.account_view_home_server(inviter_view) do
      nil -> :ok
      hs when hs == origin_server -> :ok
      _other -> {:error, :origin_mismatch}
    end
  end

  defp verify_invitee_fingerprint(invitee_account, expected_fp) do
    case Scopes.view(:account, invitee_account) do
      {:ok, view} when view != nil ->
        case Protocol.account_view_fingerprint(view) do
          ^expected_fp -> :ok
          nil -> :ok
          _ -> {:error, :fingerprint_mismatch}
        end

      _ ->
        :ok
    end
  end

  defp check_pending_caps(invitee_account, inviter_server) do
    now = DateTime.utc_now()

    total_pending =
      Repo.one(
        from(i in "federated_invites",
          where:
            i.invitee_account == ^invitee_account and i.status == "pending" and
              i.expires_at > ^now,
          select: count()
        )
      )

    origin_pending =
      Repo.one(
        from(i in "federated_invites",
          where:
            i.invitee_account == ^invitee_account and
              i.inviter_server == ^inviter_server and i.status == "pending" and
              i.expires_at > ^now,
          select: count()
        )
      )

    if total_pending >= @max_pending_invites_per_user or
         origin_pending >= @max_pending_invites_per_origin do
      {:error, :rate_limited}
    else
      :ok
    end
  end

  defp store_received_invite(inviter_server, verified, raw_invite) do
    now = DateTime.utc_now()

    with :ok <- check_pending_caps(verified.invitee_account, inviter_server) do
      expires_at = DateTime.from_unix!(verified.expires, :millisecond)
      id = Ecto.UUID.bingenerate()

      Repo.insert_all(
        "federated_invites",
        [
          %{
            id: id,
            invite_hash: verified.invite_hash,
            workspace: verified.workspace,
            invitee_account: verified.invitee_account,
            inviter_account: verified.inviter_account,
            inviter_server: inviter_server,
            role: verified.role,
            raw_invite: raw_invite,
            expires_at: expires_at,
            status: "pending",
            inserted_at: now,
            updated_at: now
          }
        ],
        on_conflict: :nothing,
        conflict_target: [:invite_hash]
      )

      Phoenix.PubSub.broadcast(
        Refmd.PubSub,
        topic(verified.invitee_account),
        {:federated_invite_received, verified.workspace}
      )

      {:ok, Map.put(verified, :id, Ecto.UUID.cast!(id))}
    end
  end

  @doc "Lists unexpired pending federated invites addressed to `account`."
  @spec list_pending(binary()) :: [map()]
  def list_pending(<<_::128>> = account) do
    now = DateTime.utc_now()

    from(i in "federated_invites",
      where: i.invitee_account == ^account and i.status == "pending" and i.expires_at > ^now,
      order_by: [desc: i.inserted_at],
      select: %{
        id: i.id,
        invite_hash: i.invite_hash,
        workspace: i.workspace,
        inviter_account: i.inviter_account,
        inviter_server: i.inviter_server,
        role: i.role,
        raw_invite: i.raw_invite,
        expires_at: i.expires_at,
        inserted_at: i.inserted_at
      }
    )
    |> Repo.all()
    |> Enum.map(fn row ->
      %{row | id: Ecto.UUID.cast!(row.id)}
    end)
  end

  @doc "Declines a pending invite locally with zero outbound S2S traffic."
  @spec decline(String.t(), binary()) :: :ok | {:error, :not_found}
  def decline(invite_id, <<_::128>> = account) when is_binary(invite_id) do
    with {:ok, raw_id} <- Ecto.UUID.dump(invite_id) do
      case Repo.update_all(
             from(i in "federated_invites",
               where: i.id == ^raw_id and i.invitee_account == ^account and i.status == "pending"
             ),
             set: [status: "declined", updated_at: DateTime.utc_now()]
           ) do
        {1, _} -> :ok
        _ -> {:error, :not_found}
      end
    else
      _ -> {:error, :not_found}
    end
  end

  @doc """
  Stage 2 (Acceptor side): Submits the invitee's signed
  `AuthorizationEntryV2::AcceptInvite` to the inviter's homeserver, imports the
  returned workspace state and participating peers, and marks the invite
  accepted.
  """
  @spec accept(String.t(), binary(), binary()) :: {:ok, binary()} | {:error, atom() | term()}
  def accept(invite_id, <<_::128>> = account, accept_entry_bytes)
      when is_binary(invite_id) and is_binary(accept_entry_bytes) do
    now = DateTime.utc_now()

    with {:ok, raw_id} <- Ecto.UUID.dump(invite_id),
         %{} = invite <-
           Repo.one(
             from(i in "federated_invites",
               where:
                 i.id == ^raw_id and i.invitee_account == ^account and
                   i.status == "pending" and i.expires_at > ^now,
               select: %{
                 id: i.id,
                 workspace: i.workspace,
                 inviter_server: i.inviter_server
               }
             )
           ),
         {:ok, %{workspace: workspace, operation: "accept_invite", invitee_account: ^account}} <-
           Protocol.authorization_entry_v2_info(accept_entry_bytes),
         true <- workspace == invite.workspace do
      result =
        if invite.inviter_server == Config.server_name() do
          submission =
            Codec.encode_submission([{ObjectType.authorization_entry_v2(), accept_entry_bytes}])

          case Scopes.submit(:workspace, workspace, submission, account) do
            {:ok, _positions} -> :ok
            {:error, reason} -> {:error, reason}
          end
        else
          join_remote_workspace(invite.inviter_server, workspace, account, accept_entry_bytes)
        end

      case result do
        :ok ->
          from(i in "federated_invites", where: i.id == ^raw_id)
          |> Repo.update_all(set: [status: "accepted", updated_at: DateTime.utc_now()])

          Refmd.Sync.Events.memberships_changed([account])
          {:ok, workspace}

        error ->
          error
      end
    else
      nil -> {:error, :not_found}
      false -> {:error, :invalid}
      {:error, _} = err -> err
      _ -> {:error, :invalid}
    end
  end

  defp join_remote_workspace(inviter_server, workspace, account, accept_entry_bytes) do
    ws_b64 = Base.url_encode64(workspace, padding: false)
    path = "/_refmd/federation/v1/workspaces/#{ws_b64}/join"

    payload =
      Jason.encode!(%{
        accept_entry: Base.encode64(accept_entry_bytes),
        account: Base.url_encode64(account, padding: false),
        account_records: Accounts.export_account_records_b64(account)
      })

    case HttpClient.signed_request(:post, inviter_server, path, payload,
           deadline_ms: 10_000,
           body_limit: 8 * 1024 * 1024
         ) do
      {:ok, %{status: 200, body: body}} ->
        with {:ok, decoded} <- Jason.decode(body) do
          Sync.import_join_state(workspace, inviter_server, decoded)
        end

      {:ok, %{status: status}} ->
        {:error, {:join_rejected, status}}

      {:error, reason} ->
        {:error, reason}
    end
  end

  defp decode_b64_list(list) when length(list) > 256, do: {:error, :too_many}

  defp decode_b64_list(list) do
    Enum.reduce_while(list, {:ok, []}, fn item, {:ok, acc} ->
      if is_binary(item) do
        case Base.decode64(item) do
          {:ok, bin} -> {:cont, {:ok, [bin | acc]}}
          :error -> {:halt, {:error, :invalid}}
        end
      else
        {:halt, {:error, :invalid}}
      end
    end)
    |> case do
      {:ok, acc} -> {:ok, Enum.reverse(acc)}
      err -> err
    end
  end
end
