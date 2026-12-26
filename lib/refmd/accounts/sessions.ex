defmodule Refmd.Accounts.Sessions do
  @moduledoc """
  Browser sessions (`tokens`) and authorized OAuth client grants
  (`attesto_refresh_tokens`) belonging to a user account.
  """

  import Ecto.Query

  alias AttestoPhoenix.Store.EctoRefreshStore
  alias Refmd.Accounts.Dbsc
  alias Refmd.OAuth.PrincipalStore
  alias Refmd.Repo

  @doc """
  Lists active browser sessions and authorized OAuth client grants for `user_id`.
  """
  def list_for_user(user_id) when is_binary(user_id) do
    browser_subject = browser_subject(user_id)
    oauth_subject = PrincipalStore.subject(user_id)
    now = DateTime.utc_now()

    browser =
      from(t in "tokens",
        left_join: d in "dbsc_sessions",
        on: d.token_jti == t.jti and is_nil(d.revoked_at),
        where: t.subject == ^browser_subject and t.expires_at > ^now,
        order_by: [desc: t.created_at],
        select: {t.jti, t.purpose, t.created_at, t.expires_at, d.last_refreshed_at}
      )
      |> Repo.all()
      |> Enum.map(fn {jti, purpose, created_at, expires_at, last_refreshed_at} ->
        %{
          id: jti,
          kind: "browser",
          label: purpose || "session",
          created_at: created_at,
          last_used_at: last_refreshed_at,
          expires_at: expires_at
        }
      end)

    oauth =
      from(r in "attesto_refresh_tokens",
        where: r.subject == ^oauth_subject and r.family_revoked == false and r.expires_at > ^now,
        order_by: [desc: r.inserted_at],
        select: {r.family_id, r.client_id, r.inserted_at, r.expires_at}
      )
      |> Repo.all()
      |> Enum.uniq_by(&elem(&1, 0))
      |> Enum.map(fn {family_id, client_id, inserted_at, expires_at} ->
        %{
          id: family_id,
          kind: "oauth",
          label: client_id || "client",
          created_at: inserted_at,
          last_used_at: nil,
          expires_at: expires_at
        }
      end)

    browser ++ oauth
  end

  @doc "Revokes an individual browser session by JTI."
  def revoke_browser(user_id, jti) when is_binary(user_id) and is_binary(jti) do
    subject = browser_subject(user_id)

    {deleted, _} =
      from(t in "tokens", where: t.subject == ^subject and t.jti == ^jti)
      |> Repo.delete_all()

    Dbsc.revoke_by_token_jti(jti)

    if deleted > 0, do: :ok, else: :not_found
  end

  @doc """
  Revokes an OAuth refresh-token family owned by `user_id` through Attesto's
  refresh store so the family revocation tombstone is recorded.
  """
  def revoke_oauth(user_id, family_id) when is_binary(user_id) and is_binary(family_id) do
    oauth_subject = PrincipalStore.subject(user_id)

    exists? =
      from(r in "attesto_refresh_tokens",
        where:
          r.subject == ^oauth_subject and r.family_id == ^family_id and r.family_revoked == false,
        limit: 1,
        select: 1
      )
      |> Repo.one()

    if exists? do
      :ok = EctoRefreshStore.revoke_family(family_id)
      :ok
    else
      :not_found
    end
  end

  @doc """
  Deletes all browser sessions and revokes/removes all OAuth grants, codes, and
  refresh tokens belonging to `user_id`. Safe to call inside a `Refmd.Repo.transaction/1`.
  """
  def delete_all_for_user(user_id) when is_binary(user_id) do
    browser_subject = browser_subject(user_id)
    oauth_subject = PrincipalStore.subject(user_id)

    from(t in "tokens", where: t.subject == ^browser_subject) |> Repo.delete_all()
    Dbsc.delete_all_for_user(user_id)
    {:ok, _} = EctoRefreshStore.revoke_families(subject: oauth_subject)
    from(r in "attesto_refresh_tokens", where: r.subject == ^oauth_subject) |> Repo.delete_all()

    from(a in "attesto_authorization_codes", where: a.subject == ^oauth_subject)
    |> Repo.delete_all()

    from(g in "attesto_consent_grants", where: g.subject == ^oauth_subject) |> Repo.delete_all()
    :ok
  end

  defp browser_subject(user_id), do: "user?id=#{user_id}"
end
