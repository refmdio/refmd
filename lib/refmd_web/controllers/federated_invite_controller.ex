defmodule RefmdWeb.FederatedInviteController do
  @moduledoc """
  Client-to-Server (C2S) endpoints for local federated handle management and
  two-stage consent-first federated invitations (`/api/account/handle`,
  `/api/federated-invites*`).
  """

  use RefmdWeb, :controller

  import RefmdWeb.ApiHelpers

  alias Refmd.Federation.{Accounts, Config, Invites}

  @doc "GET /api/account/handle"
  def show_handle(conn, _params) do
    user = conn.assigns.current_user
    server = Config.server_name()

    json(conn, %{
      handle: user.handle,
      server_name: server,
      full_handle: if(user.handle, do: "@#{user.handle}:#{server}", else: nil),
      federation_enabled: Config.enabled?()
    })
  end

  @doc "GET /api/account/handle/available?handle=<localpart>"
  def handle_available(conn, %{"handle" => localpart}) when is_binary(localpart) do
    case Accounts.check_handle_available(conn.assigns.current_user, localpart) do
      {:ok, result} -> json(conn, result)
      {:error, :invalid} -> bad_request(conn)
    end
  end

  def handle_available(conn, _params), do: bad_request(conn)

  @doc "POST /api/account/handle"
  def claim_handle(conn, %{"handle" => localpart}) when is_binary(localpart) do
    case Accounts.claim_handle(conn.assigns.current_user, localpart) do
      {:ok, result} ->
        json(conn, result)

      {:error, :taken} ->
        conn |> put_status(409) |> json(%{error: "handle_taken"})

      {:error, :no_account} ->
        conn |> put_status(422) |> json(%{error: "account_not_initialized"})

      {:error, :invalid} ->
        bad_request(conn)
    end
  end

  def claim_handle(conn, _params), do: bad_request(conn)

  @doc "GET /api/federated-invites"
  def index(conn, _params) do
    case conn.assigns.current_user.account_id do
      <<_::128>> = account ->
        invites =
          account
          |> Invites.list_pending()
          |> Enum.map(fn inv ->
            %{
              id: inv.id,
              invite_hash: Base.encode64(inv.invite_hash),
              workspace: encode_id(inv.workspace),
              inviter_account: encode_id(inv.inviter_account),
              inviter_server: inv.inviter_server,
              role: encode_id(inv.role),
              invite: Base.encode64(inv.raw_invite),
              expires_at: to_iso8601(inv.expires_at),
              received_at: to_iso8601(inv.inserted_at)
            }
          end)

        json(conn, %{invites: invites})

      _ ->
        json(conn, %{invites: []})
    end
  end

  @doc "POST /api/federated-invites (Stage 1: send signed FederatedInvite to invitee's server)"
  def create(conn, %{
        "workspace" => ws_b64,
        "invitee_server" => invitee_server,
        "invite" => invite_b64
      })
      when is_binary(ws_b64) and is_binary(invitee_server) and is_binary(invite_b64) do
    with {:ok, workspace} <- workspace_manager(conn, ws_b64),
         {:ok, raw_invite} <- Base.decode64(invite_b64),
         {:ok, verified} <-
           Invites.send_invite(
             conn.assigns.current_user.account_id,
             workspace,
             invitee_server,
             raw_invite
           ) do
      conn
      |> put_status(201)
      |> json(%{
        invite_hash: Base.encode64(verified.invite_hash),
        workspace: ws_b64,
        invitee_account: encode_id(verified.invitee_account)
      })
    else
      {:error, :forbidden} ->
        forbidden(conn)

      {:error, :not_found} ->
        not_found(conn)

      {:error, :rate_limited} ->
        conn |> put_status(429) |> json(%{error: "rate_limited"})

      {:error, {:remote_rejected, _}} ->
        conn |> put_status(502) |> json(%{error: "remote_rejected"})

      _ ->
        bad_request(conn)
    end
  end

  def create(conn, _params), do: bad_request(conn)

  @doc "POST /api/federated-invites/:id/accept (Stage 2: accept with signed AcceptInvite entry)"
  def accept(conn, %{"id" => invite_id, "accept_entry" => entry_b64})
      when is_binary(invite_id) and is_binary(entry_b64) do
    with <<_::128>> = account <- conn.assigns.current_user.account_id,
         {:ok, entry_bytes} <- Base.decode64(entry_b64),
         {:ok, workspace} <- Invites.accept(invite_id, account, entry_bytes) do
      json(conn, %{ok: true, workspace: encode_id(workspace)})
    else
      {:error, :not_found} -> not_found(conn)
      {:error, :forbidden} -> forbidden(conn)
      {:error, {:join_rejected, _}} -> conn |> put_status(502) |> json(%{error: "join_rejected"})
      _ -> bad_request(conn)
    end
  end

  def accept(conn, _params), do: bad_request(conn)

  @doc "POST /api/federated-invites/:id/decline (Stage 2: local decline, zero S2S leak)"
  def decline(conn, %{"id" => invite_id}) when is_binary(invite_id) do
    with <<_::128>> = account <- conn.assigns.current_user.account_id,
         :ok <- Invites.decline(invite_id, account) do
      send_resp(conn, 204, "")
    else
      {:error, :not_found} -> not_found(conn)
      _ -> forbidden(conn)
    end
  end

  defp to_iso8601(%DateTime{} = dt), do: DateTime.to_iso8601(dt)

  defp to_iso8601(%NaiveDateTime{} = ndt),
    do: ndt |> DateTime.from_naive!("Etc/UTC") |> DateTime.to_iso8601()
end
