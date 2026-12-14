defmodule Refmd.Accounts.Dbsc do
  @moduledoc """
  W3C Device Bound Session Credentials (DBSC) progressive enhancement for
  browser sessions.

  Browser sign-in emits `Secure-Session-Registration` alongside the standard
  session cookie. Browsers supporting DBSC register a hardware-backed key pair
  at `POST /api/dbsc/register`, upgrading the session so that requests require
  both the session cookie and a short-lived (10-minute) DBSC cookie that only
  the bound device can refresh at `POST /api/dbsc/refresh`. Browsers without
  DBSC support keep using the standard session cookie unchanged.
  """

  import Ecto.Query

  alias Refmd.Accounts.{DbscSession, SignOut, Token, User}
  alias Refmd.Repo

  @cookie_salt "dbsc_bound_cookie"
  @cookie_max_age 600
  @reg_challenge_ttl 600
  @refresh_challenge_ttl 300
  @allowed_algs ~w(ES384 ES256 RS256)
  @private_jwk_fields ~w(d p q dp dq qi oth k priv)

  @doc "Short-lived DBSC cookie lifetime in seconds (10 minutes)."
  @spec cookie_max_age() :: pos_integer()
  def cookie_max_age, do: @cookie_max_age

  @doc "DBSC short-lived cookie name (`__Host-` prefixed when HTTPS cookies are enabled)."
  @spec cookie_name() :: String.t()
  def cookie_name do
    if secure_cookies?(), do: "__Host-refmd_dbsc", else: "refmd_dbsc"
  end

  @doc "Whether the DBSC cookie carries the `Secure` attribute."
  @spec secure_cookies?() :: boolean()
  def secure_cookies? do
    Application.get_env(:refmd, :secure_cookies, false)
  end

  @doc "Cookie options for `Plug.Conn.put_resp_cookie/4` and `delete_resp_cookie/3`."
  @spec cookie_opts() :: keyword()
  def cookie_opts do
    [
      path: "/",
      http_only: true,
      same_site: "Lax",
      secure: secure_cookies?(),
      max_age: @cookie_max_age
    ]
  end

  @doc "Cookie attributes string for DBSC JSON session instructions."
  @spec cookie_attributes() :: String.t()
  def cookie_attributes do
    if secure_cookies?() do
      "Path=/; HttpOnly; SameSite=Lax; Secure"
    else
      "Path=/; HttpOnly; SameSite=Lax"
    end
  end

  @doc """
  Formats the RFC 9651 `Secure-Session-Registration` response header value for
  `challenge`.
  """
  @spec registration_header(String.t()) :: String.t()
  def registration_header(challenge) when is_binary(challenge) do
    ~s|(ES384 ES256 RS256); path="/api/dbsc/register"; challenge="#{challenge}"|
  end

  @doc """
  Formats the RFC 9651 `Secure-Session-Challenge` response header value for
  `challenge` and `session_id`.
  """
  @spec challenge_header(String.t(), String.t()) :: String.t()
  def challenge_header(challenge, session_id)
      when is_binary(challenge) and is_binary(session_id) do
    ~s|"#{challenge}"; id="#{session_id}"|
  end

  @doc """
  Generates the `extra_data` map containing a single-use registration challenge
  stored on a newly issued browser `tokens` row.
  """
  @spec new_registration_extra(DateTime.t()) :: {String.t(), map()}
  def new_registration_extra(%DateTime{} = now) do
    challenge = random_token(32)
    expires_at = DateTime.to_unix(DateTime.add(now, @reg_challenge_ttl, :second))

    {challenge,
     %{
       "dbsc_reg_challenge" => challenge,
       "dbsc_reg_expires_at" => expires_at
     }}
  end

  @doc """
  Registers a DBSC key pair for an authenticated browser session, atomically
  upgrading `tokens.purpose` from `"user"` to `"dbsc"` and returning the
  created `%DbscSession{}` and signed short-lived DBSC cookie value.
  """
  @spec register(User.t(), Token.t(), String.t()) ::
          {:ok, DbscSession.t(), String.t()} | {:error, atom()}
  def register(%User{} = user, %Token{} = token_row, proof_jwt) when is_binary(proof_jwt) do
    now = DateTime.utc_now() |> DateTime.truncate(:second)

    with :ok <- check_registration_eligible(token_row, now),
         expected_challenge = token_row.extra_data["dbsc_reg_challenge"],
         {:ok, alg, public_jwk} <- verify_registration_proof(proof_jwt, expected_challenge) do
      session_id = random_token(24)

      Repo.transaction(fn ->
        {updated, _} =
          from(t in Token,
            where: t.jti == ^token_row.jti and t.purpose == "user" and t.expires_at > ^now
          )
          |> Repo.update_all(set: [purpose: "dbsc", extra_data: %{}])

        if updated != 1 do
          Repo.rollback(:already_registered)
        end

        dbsc_session =
          %DbscSession{
            session_id: session_id,
            user_id: user.id,
            token_jti: token_row.jti,
            public_key_jwk: public_jwk,
            alg: alg,
            last_refreshed_at: now,
            expires_at: token_row.expires_at
          }
          |> Repo.insert!()

        {dbsc_session, sign_cookie(dbsc_session)}
      end)
      |> case do
        {:ok, {dbsc_session, cookie}} -> {:ok, dbsc_session, cookie}
        {:error, reason} -> {:error, reason}
      end
    end
  end

  @doc """
  Processes a DBSC refresh request for `session_id` with an optional
  `Secure-Session-Response` JWT proof.

  Returns:
    * `{:ok, dbsc_session, fresh_cookie}` — proof verified and consumed.
    * `{:challenge, session_id, fresh_challenge}` — proof missing, stale, or
      invalid; caller should respond with `403` and `Secure-Session-Challenge`.
    * `:terminate` — session unknown, revoked, expired, or user signed out;
      caller should respond with `200 {"session_identifier": ..., "continue": false}`.
  """
  @spec refresh(String.t(), String.t() | nil) ::
          {:ok, DbscSession.t(), String.t()}
          | {:challenge, String.t(), String.t()}
          | :terminate
  def refresh(session_id, proof_jwt) when is_binary(session_id) do
    now = DateTime.utc_now() |> DateTime.truncate(:second)

    case load_live_session(session_id, now) do
      {:ok, dbsc_session} ->
        verify_or_challenge(dbsc_session, proof_jwt, now)

      :error ->
        :terminate
    end
  end

  @doc """
  Verifies the short-lived DBSC cookie presented alongside a `"dbsc"` browser
  session token.
  """
  @spec verify_cookie(String.t() | nil, Ecto.UUID.t(), String.t()) :: :ok | :error
  def verify_cookie(cookie, user_id, token_jti)
      when is_binary(cookie) and is_binary(user_id) and is_binary(token_jti) do
    now = DateTime.utc_now() |> DateTime.truncate(:second)

    with {:ok, %{"sid" => session_id, "jti" => ^token_jti, "sub" => ^user_id}} <-
           Plug.Crypto.verify(signing_secret(), @cookie_salt, cookie, max_age: @cookie_max_age),
         true <- session_active?(session_id, user_id, token_jti, now) do
      :ok
    else
      _ -> :error
    end
  end

  def verify_cookie(_, _, _), do: :error

  @doc "Revokes the DBSC session bound to `token_jti` (if any)."
  @spec revoke_by_token_jti(String.t()) :: :ok
  def revoke_by_token_jti(token_jti) when is_binary(token_jti) do
    now = DateTime.utc_now() |> DateTime.truncate(:second)

    from(s in DbscSession, where: s.token_jti == ^token_jti and is_nil(s.revoked_at))
    |> Repo.update_all(set: [revoked_at: now, challenge: nil, challenge_expires_at: nil])

    :ok
  end

  @doc "Revokes all DBSC sessions belonging to `user_id`."
  @spec revoke_all_for_user(Ecto.UUID.t()) :: :ok
  def revoke_all_for_user(user_id) when is_binary(user_id) do
    now = DateTime.utc_now() |> DateTime.truncate(:second)

    from(s in DbscSession, where: s.user_id == ^user_id and is_nil(s.revoked_at))
    |> Repo.update_all(set: [revoked_at: now, challenge: nil, challenge_expires_at: nil])

    :ok
  end

  @doc "Deletes all DBSC sessions belonging to `user_id` (used on account deletion)."
  @spec delete_all_for_user(Ecto.UUID.t()) :: :ok
  def delete_all_for_user(user_id) when is_binary(user_id) do
    from(s in DbscSession, where: s.user_id == ^user_id) |> Repo.delete_all()
    :ok
  end

  defp check_registration_eligible(%Token{purpose: "user", extra_data: extra}, now)
       when is_map(extra) do
    with challenge when is_binary(challenge) and byte_size(challenge) >= 16 <-
           extra["dbsc_reg_challenge"],
         exp when is_integer(exp) <- extra["dbsc_reg_expires_at"],
         true <- DateTime.to_unix(now) <= exp do
      :ok
    else
      _ -> {:error, :invalid_challenge}
    end
  end

  defp check_registration_eligible(%Token{purpose: "dbsc"}, _now),
    do: {:error, :already_registered}

  defp check_registration_eligible(_token, _now), do: {:error, :invalid_session}

  defp load_live_session(session_id, now) do
    with %DbscSession{} = session <- Repo.get_by(DbscSession, session_id: session_id),
         true <- is_nil(session.revoked_at),
         true <- DateTime.compare(session.expires_at, now) == :gt,
         %Token{} = token <- Repo.get(Token, session.token_jti),
         true <- token.purpose == "dbsc",
         true <- DateTime.compare(token.expires_at, now) == :gt,
         {:ok, user} <- Refmd.Accounts.get_active_user(session.user_id),
         false <- SignOut.revoked?(user, DateTime.to_unix(token.created_at, :millisecond)) do
      {:ok, session}
    else
      _ -> :error
    end
  end

  defp verify_or_challenge(%DbscSession{} = session, nil, now) do
    issue_fresh_challenge(session, now)
  end

  defp verify_or_challenge(%DbscSession{} = session, proof_jwt, now) when is_binary(proof_jwt) do
    with challenge when is_binary(challenge) <- session.challenge,
         %DateTime{} = exp <- session.challenge_expires_at,
         true <- DateTime.compare(exp, now) == :gt,
         :ok <- verify_refresh_proof(proof_jwt, session.public_key_jwk, session.alg, challenge) do
      {updated, _} =
        from(s in DbscSession,
          where:
            s.id == ^session.id and s.challenge == ^challenge and is_nil(s.revoked_at) and
              s.expires_at > ^now
        )
        |> Repo.update_all(
          set: [
            challenge: nil,
            challenge_expires_at: nil,
            last_refreshed_at: now,
            updated_at: now
          ]
        )

      if updated == 1 do
        {:ok, %{session | challenge: nil, challenge_expires_at: nil, last_refreshed_at: now},
         sign_cookie(session)}
      else
        issue_fresh_challenge(session, now)
      end
    else
      _ -> issue_fresh_challenge(session, now)
    end
  end

  defp issue_fresh_challenge(%DbscSession{} = session, now) do
    challenge = random_token(32)
    expires_at = DateTime.add(now, @refresh_challenge_ttl, :second)

    from(s in DbscSession, where: s.id == ^session.id)
    |> Repo.update_all(
      set: [
        challenge: challenge,
        challenge_expires_at: expires_at,
        updated_at: now
      ]
    )

    {:challenge, session.session_id, challenge}
  end

  defp verify_registration_proof(jwt, expected_challenge) do
    with {:ok, header} <- decode_protected_header(jwt),
         "dbsc+jwt" <- header["typ"],
         alg when alg in @allowed_algs <- header["alg"],
         jwk_map when is_map(jwk_map) <- header["jwk"],
         {:ok, public_jwk} <- validate_public_jwk(jwk_map, alg),
         {:ok, claims} <- verify_jwt_signature(jwt, public_jwk, alg),
         :ok <- verify_jti_challenge(claims, expected_challenge) do
      {:ok, alg, public_jwk}
    else
      _ -> {:error, :invalid_proof}
    end
  end

  defp verify_refresh_proof(jwt, stored_public_jwk, expected_alg, expected_challenge) do
    with {:ok, header} <- decode_protected_header(jwt),
         "dbsc+jwt" <- header["typ"],
         ^expected_alg <- header["alg"],
         {:ok, claims} <- verify_jwt_signature(jwt, stored_public_jwk, expected_alg),
         :ok <- verify_jti_challenge(claims, expected_challenge) do
      :ok
    else
      _ -> :error
    end
  end

  defp decode_protected_header(jwt) do
    with [encoded_header, _payload, _sig] <- String.split(jwt, "."),
         {:ok, raw} <- Base.url_decode64(encoded_header, padding: false),
         {:ok, map} when is_map(map) <- JSON.decode(raw) do
      {:ok, map}
    else
      _ -> :error
    end
  end

  defp validate_public_jwk(jwk_map, alg) do
    if Enum.any?(@private_jwk_fields, &Map.has_key?(jwk_map, &1)) do
      :error
    else
      case {alg, jwk_map} do
        {"ES384", %{"kty" => "EC", "crv" => "P-384", "x" => x, "y" => y}}
        when is_binary(x) and is_binary(y) ->
          {:ok, %{"kty" => "EC", "crv" => "P-384", "x" => x, "y" => y}}

        {"ES256", %{"kty" => "EC", "crv" => "P-256", "x" => x, "y" => y}}
        when is_binary(x) and is_binary(y) ->
          {:ok, %{"kty" => "EC", "crv" => "P-256", "x" => x, "y" => y}}

        {"RS256", %{"kty" => "RSA", "n" => n, "e" => e}} when is_binary(n) and is_binary(e) ->
          case Base.url_decode64(n, padding: false) do
            {:ok, mod} when byte_size(mod) >= 256 ->
              {:ok, %{"kty" => "RSA", "n" => n, "e" => e}}

            _ ->
              :error
          end

        _ ->
          :error
      end
    end
  end

  defp verify_jwt_signature(jwt, public_jwk, alg) do
    jwk = JOSE.JWK.from_map(public_jwk)

    case JOSE.JWS.verify_strict(jwk, [alg], jwt) do
      {true, payload, _jws} when is_binary(payload) ->
        case JSON.decode(payload) do
          {:ok, claims} when is_map(claims) -> {:ok, claims}
          _ -> :error
        end

      _ ->
        :error
    end
  rescue
    _ -> :error
  catch
    _, _ -> :error
  end

  defp verify_jti_challenge(%{"jti" => jti}, expected)
       when is_binary(jti) and is_binary(expected) do
    if byte_size(jti) == byte_size(expected) and Plug.Crypto.secure_compare(jti, expected) do
      :ok
    else
      :error
    end
  end

  defp verify_jti_challenge(_, _), do: :error

  defp session_active?(session_id, user_id, token_jti, now) do
    from(s in DbscSession,
      where:
        s.session_id == ^session_id and s.user_id == ^user_id and s.token_jti == ^token_jti and
          is_nil(s.revoked_at) and s.expires_at > ^now
    )
    |> Repo.exists?()
  end

  defp sign_cookie(%DbscSession{session_id: sid, token_jti: jti, user_id: uid}) do
    Plug.Crypto.sign(signing_secret(), @cookie_salt, %{
      "sid" => sid,
      "jti" => jti,
      "sub" => uid
    })
  end

  defp random_token(bytes) do
    :crypto.strong_rand_bytes(bytes) |> Base.url_encode64(padding: false)
  end

  defp signing_secret do
    Application.fetch_env!(:refmd, :token_signing_secret)
  end
end
