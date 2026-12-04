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

  def lookup_account(conn, %{"email" => email}) do
    with %{account_id: <<_::128>>} <- conn.assigns.current_user,
         {:ok, %{account_id: <<_::128>> = account}} <- Accounts.get_user_by_email(email) do
      json(conn, %{account: encode_id(account), log: Base.encode64(account_log(account))})
    else
      _ -> not_found(conn)
    end
  end

  def lookup_account(conn, _params), do: bad_request(conn)

  def invite(conn, %{"email" => email, "workspace" => workspace}) do
    with %{account_id: <<_::128>> = inviter} <- conn.assigns.current_user,
         {:ok, <<_::128>> = workspace} <- Base.url_decode64(workspace, padding: false),
         {:ok, _invitation} <- Invitations.invite(email, inviter, workspace) do
      url = url(~p"/login")
      Accounts.Email.invitation(email, url) |> Refmd.Mailer.deliver()
      conn |> put_status(202) |> json(%{})
    else
      _ -> bad_request(conn)
    end
  end

  def invite(conn, _params), do: bad_request(conn)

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
