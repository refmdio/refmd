defmodule RefmdWeb.InvitationController do
  @moduledoc """
  Authenticated JSON endpoints for workspace invitations (`docs/sync.md`,
  section 11.3): listing received/held invitations, declining, creating, and
  resending invitation emails.
  """

  use RefmdWeb, :controller

  import RefmdWeb.ApiHelpers

  alias Refmd.Accounts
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

    with {:ok, workspace} <- workspace_manager(conn, workspace),
         {:ok, grant} <- Base.url_decode64(encoded, padding: false),
         {:ok, view} when view != nil <- Refmd.Sync.Scopes.view(:workspace, workspace),
         {:ok, ^account, _role, email} <-
           Refmd.Protocol.workspace_view_accept_invitation(view, grant, Refmd.Clock.now_ms()),
         {:ok, invitation} <- Invitations.invite(email, account, workspace, grant) do
      case Accounts.get_user_by_email(email) do
        {:ok, %{account_id: <<_::128>> = invitee, confirmed_at: %DateTime{}}} ->
          if invitation.accepted_account,
            do: Invitations.announce(invitation),
            else: Invitations.accept(email, invitee)

        _ ->
          # At most five emails an hour to one address, however many
          # workspaces invite it.
          case Refmd.RateLimit.hit("invitation:email:" <> email, 60 * 60 * 1000, 5) do
            {:allow, _} ->
              Accounts.Email.invitation(email, url(~p"/register?#{%{email: email}}"))
              |> Refmd.Mailer.deliver()

            {:deny, _} ->
              :ok
          end
      end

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
    with {:ok, workspace} <- workspace_manager(conn, workspace),
         {:ok, %Refmd.Accounts.Invitation{}} <- Invitations.find_pending(workspace, email) do
      address = String.trim(email)

      case Refmd.RateLimit.hit("invitation:email:" <> String.downcase(address), 60 * 60 * 1000, 5) do
        {:allow, _} ->
          Accounts.Email.invitation(address, url(~p"/register?#{%{email: address}}"))
          |> Refmd.Mailer.deliver()

          send_resp(conn, 204, "")

        {:deny, _} ->
          rate_limited(conn)
      end
    else
      {:error, :forbidden} -> forbidden(conn)
      _ -> not_found(conn)
    end
  end

  def resend(conn, _params), do: bad_request(conn)
end
