defmodule Refmd.Accounts.Tokens do
  @moduledoc """
  Issues, verifies, and revokes browser session tokens backed by the `tokens`
  table and signed with `:token_signing_secret`.
  """

  import Ecto.Query

  alias Refmd.Accounts.{SignOut, Token, User}
  alias Refmd.Repo

  @salt "user_session"
  @lifetime_seconds 14 * 24 * 60 * 60

  @doc "Issues and persists a browser session token for `user`."
  @spec issue(User.t()) :: {:ok, String.t()} | {:error, Ecto.Changeset.t()}
  def issue(%User{id: user_id}) do
    jti = :crypto.strong_rand_bytes(16) |> Base.url_encode64(padding: false)
    now = DateTime.utc_now()
    expires_at = now |> DateTime.add(@lifetime_seconds, :second) |> DateTime.truncate(:second)

    token_row = %Token{
      jti: jti,
      subject: subject(user_id),
      purpose: "user",
      expires_at: expires_at
    }

    with {:ok, _} <- Repo.insert(token_row) do
      payload = %{
        "jti" => jti,
        "sub" => user_id,
        "iat" => DateTime.to_unix(now, :millisecond)
      }

      {:ok, Plug.Crypto.sign(signing_secret(), @salt, payload)}
    end
  end

  @doc "Verifies a session token and loads its active, non-revoked user."
  @spec verify(String.t()) :: {:ok, User.t()} | :error
  def verify(token) when is_binary(token) do
    with {:ok, %{"jti" => jti, "sub" => user_id, "iat" => issued_ms}} <-
           Plug.Crypto.verify(signing_secret(), @salt, token, max_age: @lifetime_seconds),
         true <- token_live?(jti, subject(user_id)),
         {:ok, user} <- Refmd.Accounts.get_active_user(user_id),
         false <- SignOut.revoked?(user, issued_ms) do
      {:ok, user}
    else
      _ -> :error
    end
  end

  def verify(_), do: :error

  @doc "Revokes a single session token."
  @spec revoke(String.t()) :: :ok
  def revoke(token) when is_binary(token) do
    case Plug.Crypto.verify(signing_secret(), @salt, token, max_age: :infinity) do
      {:ok, %{"jti" => jti}} ->
        from(t in Token, where: t.jti == ^jti) |> Repo.delete_all()
        :ok

      _ ->
        :ok
    end
  end

  def revoke(_), do: :ok

  @doc "Revokes every stored browser session token of `user_id`."
  @spec revoke_all_for_user(Ecto.UUID.t()) :: :ok
  def revoke_all_for_user(user_id) when is_binary(user_id) do
    from(t in Token, where: t.subject == ^subject(user_id)) |> Repo.delete_all()
    :ok
  end

  defp token_live?(jti, sub) do
    now = DateTime.utc_now()

    from(t in Token, where: t.jti == ^jti and t.subject == ^sub and t.expires_at > ^now)
    |> Repo.exists?()
  end

  defp subject(user_id), do: "user?id=#{user_id}"

  defp signing_secret do
    Application.fetch_env!(:refmd, :token_signing_secret)
  end
end
