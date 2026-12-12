defmodule RefmdWeb.ApiController do
  @moduledoc """
  The HTTPS endpoints of `docs/sync.md`, sections 2 and 11: socket tokens,
  account lookup, and invitations.
  """

  use RefmdWeb, :controller

  alias Refmd.Accounts
  alias Refmd.Accounts.{Deletion, EmailChange, Invitations, Methods, Passkeys, Password}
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
    passkeys = Passkeys.list_for_user(user)

    oidc_provider =
      case Methods.oidc_provider() do
        %{name: name} when is_binary(name) -> name
        _ -> nil
      end

    json(conn, %{
      email: to_string(user.email),
      has_password: is_binary(user.hashed_password) and user.hashed_password != "",
      passkey_count: length(passkeys),
      passkeys: passkeys,
      methods: Enum.map(Methods.enabled(), &Atom.to_string/1),
      linked_providers: Methods.linked_providers(user),
      oidc_provider: oidc_provider
    })
  end

  @doc """
  Sets a password for a user who registered via an external provider or email
  code, or changes an existing password after verifying the current one or an
  emailed reset code.
  """
  def set_password(conn, params) do
    user = conn.assigns.current_user

    case Password.change(
           user,
           params["password"],
           params["password_confirmation"],
           params["current_password"],
           params["reset_code"]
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

  @doc "Emails a password reset verification code to the signed-in user."
  def request_password_reset_code(conn, _params) do
    case Password.request_reset_code(
           to_string(conn.assigns.current_user.email),
           reveal_rate_limit: true
         ) do
      :ok -> send_resp(conn, 204, "")
      {:error, :forbidden} -> forbidden(conn)
      {:error, :rate_limited} -> conn |> put_status(429) |> json(%{error: "rate_limited"})
    end
  end

  @doc "Removes the signed-in user's password when another sign-in method remains."
  def remove_password(conn, _params) do
    case Password.remove(conn.assigns.current_user) do
      {:ok, _updated} -> json(conn, %{has_password: false})
      {:error, reason} -> conn |> put_status(422) |> json(%{error: Atom.to_string(reason)})
    end
  end

  @doc "Lists the signed-in user's registered passkeys."
  def list_passkeys(conn, _params) do
    json(conn, %{passkeys: Passkeys.list_for_user(conn.assigns.current_user)})
  end

  @doc "Renames one of the signed-in user's passkeys."
  def rename_passkey(conn, %{"id" => id} = params) do
    case Passkeys.rename(conn.assigns.current_user, id, params["label"]) do
      {:ok, passkey} -> json(conn, passkey)
      {:error, :not_found} -> not_found(conn)
    end
  end

  @doc "Deletes one of the signed-in user's passkeys (unless it is the last method)."
  def delete_passkey(conn, %{"id" => id}) do
    case Passkeys.delete(conn.assigns.current_user, id) do
      :ok -> send_resp(conn, 204, "")
      {:error, :last_method} -> conn |> put_status(422) |> json(%{error: "last_method"})
      {:error, :not_found} -> not_found(conn)
    end
  end

  @doc "Unlinks an OIDC or GitHub external identity from the signed-in user."
  def unlink_identity(conn, %{"provider" => provider}) do
    case Methods.unlink_provider(conn.assigns.current_user, provider) do
      :ok -> send_resp(conn, 204, "")
      {:error, :last_method} -> conn |> put_status(422) |> json(%{error: "last_method"})
      {:error, :not_found} -> not_found(conn)
      {:error, :invalid} -> bad_request(conn)
    end
  end

  @doc "Sends a verification code to a new email address for the signed-in user."
  def request_email_change(conn, params) do
    case EmailChange.request(conn.assigns.current_user, params["email"]) do
      :ok -> send_resp(conn, 204, "")
      {:error, :email_taken} -> conn |> put_status(409) |> json(%{error: "email_taken"})
      {:error, :rate_limited} -> conn |> put_status(429) |> json(%{error: "rate_limited"})
      {:error, reason} -> conn |> put_status(422) |> json(%{error: Atom.to_string(reason)})
    end
  end

  @doc "Confirms changing the signed-in user's email address using the emailed code."
  def confirm_email_change(conn, params) do
    case EmailChange.confirm(
           conn.assigns.current_user,
           params["email"],
           params["code"],
           params["current_password"]
         ) do
      {:ok, updated} ->
        json(conn, %{email: to_string(updated.email)})

      {:error, :email_taken} ->
        conn |> put_status(409) |> json(%{error: "email_taken"})

      {:error, reason} ->
        conn |> put_status(422) |> json(%{error: Atom.to_string(reason)})
    end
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

  @doc "Lists active browser sessions and authorized OAuth client grants."
  def list_sessions(conn, _params) do
    import Ecto.Query

    user = conn.assigns.current_user
    subject = "user?id=#{user.id}"
    now = DateTime.utc_now()

    browser =
      from(t in "tokens",
        where: t.subject == ^subject and t.expires_at > ^now,
        order_by: [desc: t.created_at],
        select: {t.jti, t.purpose, t.created_at, t.expires_at}
      )
      |> Refmd.Repo.all()
      |> Enum.map(fn {jti, purpose, created_at, expires_at} ->
        %{
          id: jti,
          kind: "browser",
          label: purpose || "session",
          created_at: to_iso(created_at),
          last_used_at: nil,
          expires_at: to_iso(expires_at)
        }
      end)

    oauth =
      from(r in "attesto_refresh_tokens",
        where: r.subject == ^user.id and r.family_revoked == false and r.expires_at > ^now,
        order_by: [desc: r.inserted_at],
        select: {r.family_id, r.client_id, r.inserted_at, r.expires_at}
      )
      |> Refmd.Repo.all()
      |> Enum.uniq_by(&elem(&1, 0))
      |> Enum.map(fn {family_id, client_id, inserted_at, expires_at} ->
        %{
          id: family_id,
          kind: "oauth",
          label: client_id || "client",
          created_at: to_iso(inserted_at),
          last_used_at: nil,
          expires_at: to_iso(expires_at)
        }
      end)

    json(conn, %{sessions: browser ++ oauth})
  end

  @doc "Revokes an individual browser session or OAuth client grant."
  def revoke_session(conn, %{"kind" => "browser", "id" => jti}) when is_binary(jti) do
    import Ecto.Query

    subject = "user?id=#{conn.assigns.current_user.id}"

    {deleted, _} =
      from(t in "tokens", where: t.subject == ^subject and t.jti == ^jti)
      |> Refmd.Repo.delete_all()

    if deleted > 0, do: send_resp(conn, 204, ""), else: not_found(conn)
  end

  def revoke_session(conn, %{"kind" => "oauth", "id" => family_id}) when is_binary(family_id) do
    import Ecto.Query

    user_id = conn.assigns.current_user.id

    {deleted, _} =
      from(r in "attesto_refresh_tokens",
        where: r.subject == ^user_id and r.family_id == ^family_id
      )
      |> Refmd.Repo.delete_all()

    if deleted > 0, do: send_resp(conn, 204, ""), else: not_found(conn)
  end

  def revoke_session(conn, _params), do: bad_request(conn)

  @doc "Lists workspace invitations addressed to the signed-in user."
  def received_invitations(conn, _params) do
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
  def decline_invitation(conn, %{"id" => id}) do
    case Invitations.decline(id, conn.assigns.current_user.email) do
      :ok -> send_resp(conn, 204, "")
      {:error, :not_found} -> not_found(conn)
    end
  end

  @doc "Previews personal and blocking shared workspaces before deleting the account."
  def deletion_preview(conn, _params) do
    user = conn.assigns.current_user
    preview = Deletion.preview(user)

    json(conn, %{
      email: to_string(user.email),
      has_password: is_binary(user.hashed_password) and user.hashed_password != "",
      personal_workspaces: Enum.map(preview.personal_workspaces, &encode_id/1),
      blocking_shared_workspaces: Enum.map(preview.blocking_shared_workspaces, &encode_id/1),
      shared_workspaces: Enum.map(preview.shared_workspaces, &encode_id/1)
    })
  end

  @doc "Emails a one-time confirmation code for account deletion."
  def delete_account_code(conn, _params) do
    case Deletion.send_code(conn.assigns.current_user) do
      :ok ->
        send_resp(conn, 204, "")

      {:error, :rate_limited} ->
        conn |> put_status(429) |> json(%{error: "rate_limited"})

      {:error, _} ->
        conn |> put_status(422) |> json(%{error: "invalid"})
    end
  end

  @doc "Permanently deletes the signed-in user's account after re-authentication."
  def delete_account(conn, params) do
    user = conn.assigns.current_user

    reauth =
      cond do
        is_binary(params["code"]) and String.trim(params["code"]) != "" ->
          {:code, params["code"]}

        is_binary(params["password"]) and params["password"] != "" ->
          {:password, params["password"]}

        true ->
          nil
      end

    case Deletion.delete(user, reauth: reauth) do
      :ok ->
        conn
        |> clear_session()
        |> send_resp(204, "")

      {:error, {:blocking_workspaces, workspaces}} ->
        conn
        |> put_status(409)
        |> json(%{
          error: "blocking_workspaces",
          workspaces: Enum.map(workspaces, &encode_id/1)
        })

      {:error, reason} when reason in [:reauth_required, :invalid_credentials] ->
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

  @doc "Re-sends the invitation email for a held unaccepted workspace invitation."
  def resend_invitation(conn, %{"workspace" => workspace, "email" => email})
      when is_binary(email) do
    with {:ok, workspace} <- manager(conn, workspace),
         {:ok, %Refmd.Accounts.Invitation{}} <- Invitations.find_pending(workspace, email) do
      address = String.trim(email)

      case Refmd.RateLimit.hit("invitation:email:" <> String.downcase(address), 60 * 60 * 1000, 5) do
        {:allow, _} ->
          Accounts.Email.invitation(address, url(~p"/register?#{%{email: address}}"))
          |> Refmd.Mailer.deliver()

          send_resp(conn, 204, "")

        {:deny, _} ->
          conn |> put_status(429) |> json(%{error: "rate_limited"})
      end
    else
      {:error, :forbidden} -> forbidden(conn)
      _ -> not_found(conn)
    end
  end

  def resend_invitation(conn, _params), do: bad_request(conn)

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

  defp to_iso(%DateTime{} = dt), do: DateTime.to_iso8601(dt)

  defp to_iso(%NaiveDateTime{} = ndt),
    do: ndt |> DateTime.from_naive!("Etc/UTC") |> DateTime.to_iso8601()

  defp to_iso(_), do: nil

  defp encode_id(nil), do: nil
  defp encode_id(id), do: Base.url_encode64(id, padding: false)

  defp not_found(conn), do: conn |> put_status(404) |> json(%{error: "not_found"})
  defp bad_request(conn), do: conn |> put_status(400) |> json(%{error: "invalid"})
end
