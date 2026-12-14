defmodule RefmdWeb.InvitationController do
  @moduledoc """
  Authenticated JSON endpoints for workspace invitations (`docs/sync.md`,
  section 11.3): listing received/held invitations, declining, creating, and
  resending invitation emails.
  """

  use RefmdWeb, :controller

  import RefmdWeb.ApiHelpers

  alias Refmd.Accounts.Invitations

  @doc "Lists workspace invitations addressed to the signed-in user."
  def received(conn, _params) do
    user = conn.assigns.current_user

    invitations =
      Invitations.received_for(user.email, user.account_id)
      |> Enum.map(fn inv ->
        %{
          id: inv.id,
          workspace: encode_id(inv.workspace),
          inserted_at: DateTime.to_iso8601(inv.inserted_at),
          accepted: inv.accepted_account != nil
        }
      end)

    json(conn, %{invitations: invitations})
  end

  @doc "Declines a received workspace invitation."
  def decline(conn, %{"id" => id}) do
    case Invitations.decline(id, conn.assigns.current_user.email) do
      :ok -> send_resp(conn, 204, "")
      {:error, :not_found} -> not_found(conn)
    end
  end

  @doc """
  The invitations the server holds for a workspace, for its members who may
  add members (docs/sync.md, section 11.3). Clients check each signed
  invitation themselves.
  """
  def index(conn, %{"workspace" => workspace}) do
    case workspace_manager(conn, workspace) do
      {:ok, workspace} ->
        invitations =
          Enum.map(Invitations.held(workspace), fn invitation ->
            %{
              email: to_string(invitation.email),
              invitation: Base.url_encode64(invitation.grant, padding: false),
              accepted: invitation.accepted_account != nil
            }
          end)

        json(conn, %{invitations: invitations})

      {:error, :forbidden} ->
        forbidden(conn)

      _ ->
        bad_request(conn)
    end
  end

  def index(conn, _params), do: bad_request(conn)

  @doc """
  Records an invitation that a device of a member who may add members signed
  (docs/sync.md, section 11.3), and emails the address. If the address already
  belongs to an account, the managers' devices are told at once instead.
  """
  def create(conn, %{"workspace" => workspace, "invitation" => encoded})
      when is_binary(encoded) do
    account = conn.assigns.current_user.account_id
    register_url = fn email -> url(~p"/register?#{%{email: email}}") end

    with {:ok, workspace} <- workspace_manager(conn, workspace),
         {:ok, grant} <- Base.url_decode64(encoded, padding: false),
         :ok <- Invitations.create_from_grant(account, workspace, grant, register_url) do
      conn |> put_status(202) |> json(%{})
    else
      {:error, :forbidden} -> forbidden(conn)
      _ -> bad_request(conn)
    end
  end

  def create(conn, _params), do: bad_request(conn)

  @doc "Re-sends the invitation email for a held unaccepted workspace invitation."
  def resend(conn, %{"workspace" => workspace, "email" => email})
      when is_binary(email) do
    register_url = fn address -> url(~p"/register?#{%{email: address}}") end

    with {:ok, workspace} <- workspace_manager(conn, workspace),
         :ok <- Invitations.resend_email(workspace, email, register_url) do
      send_resp(conn, 204, "")
    else
      {:error, :forbidden} -> forbidden(conn)
      {:error, :rate_limited} -> rate_limited(conn)
      _ -> not_found(conn)
    end
  end

  def resend(conn, _params), do: bad_request(conn)
end
