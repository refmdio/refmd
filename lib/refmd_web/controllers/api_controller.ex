defmodule RefmdWeb.ApiController do
  @moduledoc """
  Core authenticated HTTPS endpoints of `docs/sync.md`, sections 2 and 11:
  socket tokens, global sign-out, storage usage, and account lookup.

  Account security actions live in `RefmdWeb.AccountSecurityController` and
  invitation actions in `RefmdWeb.InvitationController`.
  """

  use RefmdWeb, :controller

  import RefmdWeb.ApiHelpers

  alias Refmd.Accounts
  alias Refmd.Sync.Objects

  def socket_token(conn, _params) do
    user = conn.assigns.current_user

    json(conn, %{
      token: RefmdWeb.SocketToken.issue(user),
      user: user.id,
      account: encode_id(user.account_id),
      expires_in: RefmdWeb.SocketToken.max_age()
    })
  end

  @doc "Ends every session and token of the user (docs/sync.md, section 2)."
  def sign_out_everywhere(conn, _params) do
    {:ok, _user} = Accounts.SignOut.everywhere(conn.assigns.current_user)
    send_resp(conn, 204, "")
  end

  @doc "Returns storage usage and quota limits for the signed-in user and its workspaces."
  def account_usage(conn, _params) do
    summary = Refmd.Sync.Quotas.usage_summary(conn.assigns.current_user.account_id)

    json(conn, %{
      account_bytes_used: summary.account_bytes_used,
      account_bytes_limit: summary.account_bytes_limit,
      workspace_bytes_limit: summary.workspace_bytes_limit,
      max_attachment_bytes: summary.max_attachment_bytes,
      workspaces:
        Enum.map(summary.workspaces, fn ws ->
          %{
            workspace: encode_id(ws.workspace),
            bytes_used: ws.bytes_used,
            attributed_to_you: ws.attributed_to_you
          }
        end)
    })
  end

  def lookup_account(conn, %{"email" => email, "workspace" => workspace}) do
    with {:ok, _workspace} <- workspace_manager(conn, workspace),
         {:ok, %{account_id: <<_::128>> = account, confirmed_at: %DateTime{}}} <-
           Accounts.get_user_by_email(email) do
      json(conn, %{
        account: encode_id(account),
        log: Base.encode64(Objects.account_log_batch(account))
      })
    else
      {:error, :forbidden} -> forbidden(conn)
      _ -> not_found(conn)
    end
  end

  def lookup_account(conn, _params), do: bad_request(conn)
end
