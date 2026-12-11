defmodule RefmdWeb.ApiController do
  @moduledoc """
  The HTTPS endpoints of `docs/sync.md`, sections 2 and 11: socket tokens,
  account lookup, and invitations.
  """

  use RefmdWeb, :controller

  alias Refmd.Accounts
  alias Refmd.Accounts.{Invitations, Passkeys, Password}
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
    {:ok, _user} = Refmd.Accounts.SignOut.everywhere(conn.assigns.current_user)
    send_resp(conn, 204, "")
  end

  @doc "Returns the signed-in user's configured and available sign-in methods."
  def auth_methods(conn, _params) do
    user = conn.assigns.current_user
    passkey_count = Passkeys.count_for_user(user)

    oidc_provider =
      case Accounts.Methods.oidc_provider() do
        %{name: name} when is_binary(name) -> name
        _ -> nil
      end

    json(conn, %{
      email: to_string(user.email),
      has_password: is_binary(user.hashed_password) and user.hashed_password != "",
      passkey_count: passkey_count,
      methods: Enum.map(Accounts.Methods.enabled(), &Atom.to_string/1),
      oidc_provider: oidc_provider
    })
  end

  @doc """
  Sets a password for a user who registered via an external provider or email
  code, or changes an existing password after verifying the current one.
  """
  def set_password(conn, params) do
    user = conn.assigns.current_user

    case Password.change(
           user,
           params["password"],
           params["password_confirmation"],
           params["current_password"]
         ) do
      {:ok, updated} ->
        conn =
          if get_session(conn, "user_token"),
            do: RefmdWeb.Session.sign_in(conn, updated),
            else: conn

        json(conn, %{has_password: true})

      {:error, :forbidden} ->
        forbidden(conn)

      {:error, reason} ->
        conn |> put_status(422) |> json(%{error: Atom.to_string(reason)})
    end
  end

  def lookup_account(conn, %{"email" => email, "workspace" => workspace}) do
    with {:ok, _workspace} <- manager(conn, workspace),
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

  @doc """
  The invitations the server holds for a workspace, for its members who may
  add members (docs/sync.md, section 11.3). Clients check each signed
  invitation themselves.
  """
  def invitations(conn, %{"workspace" => workspace}) do
    case manager(conn, workspace) do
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

  def invitations(conn, _params), do: bad_request(conn)

  @doc """
  Records an invitation that a device of a member who may add members signed
  (docs/sync.md, section 11.3), and emails the address. If the address already
  belongs to an account, the managers' devices are told at once instead.
  """
  def invite(conn, %{"workspace" => workspace, "invitation" => encoded})
      when is_binary(encoded) do
    account = conn.assigns.current_user.account_id

    with {:ok, workspace} <- manager(conn, workspace),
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

  def invite(conn, _params), do: bad_request(conn)

  # Lookups and invitations are for members who may add members to the
  # workspace (docs/sync.md, section 11.3).

  defp manager(conn, encoded) when is_binary(encoded) do
    account = conn.assigns.current_user.account_id

    with {:ok, <<_::128>> = workspace} <- Base.url_decode64(encoded, padding: false),
         true <- is_binary(account) and Refmd.Sync.Memberships.manager?(workspace, account) do
      {:ok, workspace}
    else
      false -> {:error, :forbidden}
      _ -> {:error, :invalid}
    end
  end

  defp manager(_conn, _encoded), do: {:error, :invalid}

  defp forbidden(conn), do: conn |> put_status(403) |> json(%{error: "forbidden"})

  defp encode_id(nil), do: nil
  defp encode_id(id), do: Base.url_encode64(id, padding: false)

  defp not_found(conn), do: conn |> put_status(404) |> json(%{error: "not_found"})
  defp bad_request(conn), do: conn |> put_status(400) |> json(%{error: "invalid"})
end
