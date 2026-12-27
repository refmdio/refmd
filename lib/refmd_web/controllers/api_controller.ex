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
  alias Refmd.Sync.{Attachments, Memberships, Objects, Quotas}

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
    account = conn.assigns.current_user.account_id
    limits = Quotas.limits()

    {account_bytes_used, workspaces} =
      if is_binary(account) do
        workspace_ids = Memberships.list(account)
        by_ws = Quotas.workspaces_usage_and_creators(workspace_ids)

        ws =
          Enum.map(workspace_ids, fn workspace ->
            info = Map.get(by_ws, workspace, %{bytes_used: 0, creator: nil})

            %{
              workspace: encode_id(workspace),
              bytes_used: info.bytes_used,
              attributed_to_you: info.creator == account
            }
          end)

        {Quotas.account_usage(account), ws}
      else
        {0, []}
      end

    json(conn, %{
      account_bytes_used: account_bytes_used,
      account_bytes_limit: limits.account_bytes,
      workspace_bytes_limit: limits.workspace_bytes,
      max_attachment_bytes: Attachments.max_bytes(),
      workspaces: workspaces
    })
  end

  def lookup_account(conn, %{"handle" => handle, "workspace" => workspace})
      when is_binary(handle) do
    with {:ok, _workspace} <- workspace_manager(conn, workspace),
         {:ok, resolved} <-
           Refmd.Federation.Accounts.resolve_handle(handle, conn.assigns.current_user.id) do
      json(conn, %{
        account: encode_id(resolved.account),
        handle: resolved.handle,
        home_server: resolved.home_server,
        log: Base.encode64(resolved.log)
      })
    else
      {:error, :forbidden} -> forbidden(conn)
      {:error, :rate_limited} -> conn |> put_status(429) |> json(%{error: "rate_limited"})
      {:error, :invalid} -> bad_request(conn)
      {:error, :remote_error} -> conn |> put_status(502) |> json(%{error: "remote_error"})
      _ -> not_found(conn)
    end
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
