defmodule RefmdWeb.ApiController do
  @moduledoc """
  The HTTPS endpoints of `docs/sync.md`, sections 2 and 11: socket tokens,
  account lookup, and invitations.
  """

  use RefmdWeb, :controller

  import Ecto.Query

  alias Refmd.Accounts
  alias Refmd.Accounts.Invitations
  alias Refmd.Repo
  alias Refmd.Sync.Codec

  @account_record 1

  def socket_token(conn, _params) do
    user = conn.assigns.current_user

    json(conn, %{
      token: RefmdWeb.SocketToken.issue(user),
      account: encode_id(user.account_id),
      expires_in: RefmdWeb.SocketToken.max_age()
    })
  end

  @doc "Ends every session and token of the user (docs/sync.md, section 2)."
  def sign_out_everywhere(conn, _params) do
    {:ok, _user} = Refmd.Accounts.SignOut.everywhere(conn.assigns.current_user)
    send_resp(conn, 204, "")
  end

  def lookup_account(conn, %{"email" => email, "workspace" => workspace}) do
    with {:ok, _workspace} <- manager(conn, workspace),
         {:ok, %{account_id: <<_::128>> = account, confirmed_at: %DateTime{}}} <-
           Accounts.get_user_by_email(email) do
      json(conn, %{account: encode_id(account), log: Base.encode64(account_log(account))})
    else
      {:error, :forbidden} -> forbidden(conn)
      _ -> not_found(conn)
    end
  end

  def lookup_account(conn, _params), do: bad_request(conn)

  def invite(conn, %{"email" => email, "workspace" => workspace}) do
    with {:ok, workspace} <- manager(conn, workspace),
         inviter = conn.assigns.current_user.account_id,
         {:ok, _invitation} <- Invitations.invite(email, inviter, workspace) do
      url = url(~p"/login")
      Accounts.Email.invitation(email, url) |> Refmd.Mailer.deliver()
      conn |> put_status(202) |> json(%{})
    else
      {:error, :forbidden} -> forbidden(conn)
      _ -> bad_request(conn)
    end
  end

  def invite(conn, _params), do: bad_request(conn)

  # Lookups and invitations are for members who may add members to the
  # workspace (docs/sync.md, section 11.3).
  @manage_members 9

  defp manager(conn, encoded) do
    account = conn.assigns.current_user.account_id

    with {:ok, <<_::128>> = workspace} <- Base.url_decode64(encoded, padding: false),
         true <- is_binary(account) and permitted?(workspace, account) do
      {:ok, workspace}
    else
      false -> {:error, :forbidden}
      _ -> {:error, :invalid}
    end
  end

  defp permitted?(workspace, account) do
    with {:ok, view} when view != nil <- Refmd.Sync.Scopes.view(:workspace, workspace),
         {_, _, permissions} <-
           Enum.find(Refmd.Protocol.workspace_view_state(view).members, fn {member, _, _} ->
             member == account
           end) do
      Bitwise.band(permissions, Bitwise.bsl(1, @manage_members)) != 0
    else
      _ -> false
    end
  end

  defp forbidden(conn), do: conn |> put_status(403) |> json(%{error: "forbidden"})

  defp account_log(account) do
    from(o in "objects",
      where:
        o.scope_kind == "account" and o.scope_id == ^account and o.object_type == @account_record,
      order_by: o.position,
      select: {o.position, o.stored_at, o.object_type, o.bytes}
    )
    |> Repo.all()
    |> Enum.map(fn {position, stored, type, bytes} ->
      {position, DateTime.to_unix(DateTime.from_naive!(stored, "Etc/UTC"), :millisecond), type,
       bytes}
    end)
    |> Codec.encode_batch(true)
  end

  defp encode_id(nil), do: nil
  defp encode_id(id), do: Base.url_encode64(id, padding: false)

  defp not_found(conn), do: conn |> put_status(404) |> json(%{error: "not_found"})
  defp bad_request(conn), do: conn |> put_status(400) |> json(%{error: "invalid"})
end
