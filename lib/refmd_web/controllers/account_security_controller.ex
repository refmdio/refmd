defmodule RefmdWeb.AccountSecurityController do
  @moduledoc """
  Authenticated JSON endpoints for account sign-in methods, passwords,
  passkeys, linked providers, email changes, sessions, and account deletion.
  """

  use RefmdWeb, :controller

  import RefmdWeb.ApiHelpers

  alias Refmd.Accounts.{Deletion, EmailChange, Methods, Passkeys, Password, Sessions}

  @doc "Returns the signed-in user's configured and available sign-in methods."
  def auth_methods(conn, _params) do
    user = conn.assigns.current_user
    passkeys = Passkeys.list_for_user(user)

    oidc_providers =
      Enum.map(Methods.enabled_oidc_providers(), fn provider ->
        %{
          id: if(provider.id == "oidc", do: "oidc", else: "oidc:" <> provider.id),
          slug: provider.id,
          name: provider.name
        }
      end)

    oidc_provider =
      case Methods.oidc_provider() do
        %{name: name} when is_binary(name) ->
          name

        _ ->
          Enum.find_value(oidc_providers, fn
            %{name: name} when is_binary(name) -> name
            _ -> nil
          end)
      end

    json(conn, %{
      email: to_string(user.email),
      has_password: Password.has_password?(user),
      passkey_count: length(passkeys),
      passkeys: passkeys,
      methods: Enum.map(Methods.enabled(), &Atom.to_string/1),
      linked_providers: Methods.linked_providers(user),
      oidc_provider: oidc_provider,
      oidc_providers: oidc_providers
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
        unprocessable(conn, reason)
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
      {:error, :rate_limited} -> rate_limited(conn)
    end
  end

  @doc "Removes the signed-in user's password when another sign-in method remains."
  def remove_password(conn, _params) do
    case Password.remove(conn.assigns.current_user) do
      {:ok, _updated} -> json(conn, %{has_password: false})
      {:error, reason} -> unprocessable(conn, reason)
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
      {:error, :last_method} -> unprocessable(conn, :last_method)
      {:error, :not_found} -> not_found(conn)
    end
  end

  @doc "Unlinks an OIDC or GitHub external identity from the signed-in user."
  def unlink_identity(conn, %{"provider" => provider}) do
    case Methods.unlink_provider(conn.assigns.current_user, provider) do
      :ok -> send_resp(conn, 204, "")
      {:error, :last_method} -> unprocessable(conn, :last_method)
      {:error, :not_found} -> not_found(conn)
      {:error, :invalid} -> bad_request(conn)
    end
  end

  @doc "Sends a verification code to a new email address for the signed-in user."
  def request_email_change(conn, params) do
    case EmailChange.request(conn.assigns.current_user, params["email"]) do
      :ok -> send_resp(conn, 204, "")
      {:error, :email_taken} -> conn |> put_status(409) |> json(%{error: "email_taken"})
      {:error, :rate_limited} -> rate_limited(conn)
      {:error, reason} -> unprocessable(conn, reason)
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
        unprocessable(conn, reason)
    end
  end

  @doc "Lists active browser sessions and authorized OAuth client grants."
  def list_sessions(conn, _params) do
    sessions =
      conn.assigns.current_user.id
      |> Sessions.list_for_user()
      |> Enum.map(fn session ->
        %{
          session
          | created_at: to_iso(session.created_at),
            expires_at: to_iso(session.expires_at)
        }
      end)

    json(conn, %{sessions: sessions})
  end

  @doc "Revokes an individual browser session or OAuth client grant."
  def revoke_session(conn, %{"kind" => "browser", "id" => jti}) when is_binary(jti) do
    case Sessions.revoke_browser(conn.assigns.current_user.id, jti) do
      :ok -> send_resp(conn, 204, "")
      :not_found -> not_found(conn)
    end
  end

  def revoke_session(conn, %{"kind" => "oauth", "id" => family_id}) when is_binary(family_id) do
    case Sessions.revoke_oauth(conn.assigns.current_user.id, family_id) do
      :ok -> send_resp(conn, 204, "")
      :not_found -> not_found(conn)
    end
  end

  def revoke_session(conn, _params), do: bad_request(conn)

  @doc "Previews personal and blocking shared workspaces before deleting the account."
  def deletion_preview(conn, _params) do
    user = conn.assigns.current_user
    preview = Deletion.preview(user)

    json(conn, %{
      email: to_string(user.email),
      has_password: Password.has_password?(user),
      personal_workspaces: Enum.map(preview.personal_workspaces, &encode_id/1),
      blocking_shared_workspaces: Enum.map(preview.blocking_shared_workspaces, &encode_id/1),
      shared_workspaces: Enum.map(preview.shared_workspaces, &encode_id/1)
    })
  end

  @doc "Emails a one-time confirmation code for account deletion."
  def delete_account_code(conn, _params) do
    case Deletion.send_code(conn.assigns.current_user) do
      :ok -> send_resp(conn, 204, "")
      {:error, :rate_limited} -> rate_limited(conn)
      {:error, _} -> unprocessable(conn, :invalid)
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
        unprocessable(conn, reason)
    end
  end
end
