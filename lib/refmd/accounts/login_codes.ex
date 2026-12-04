defmodule Refmd.Accounts.LoginCodes do
  @moduledoc """
  One-time login codes. A code has eight digits, is valid for 15 minutes,
  accepts at most five attempts, and is deleted when it is used. Codes are
  stored as HMAC-SHA256 values under the token signing secret, so a copy of the
  database does not reveal them.
  """

  require Ash.Query

  alias Refmd.Accounts.{LoginCode, Methods, User}

  @lifetime_seconds 15 * 60
  @max_attempts 5

  @doc """
  Creates a code for `email` with `purpose` `:email` or `:operator`, replacing
  earlier codes of the same purpose, and returns it.
  """
  @spec issue(String.t(), :email | :operator) :: {:ok, String.t()} | {:error, term()}
  def issue(email, purpose) do
    code = :crypto.strong_rand_bytes(5) |> :binary.decode_unsigned() |> rem(100_000_000)
    code = code |> Integer.to_string() |> String.pad_leading(8, "0")

    LoginCode
    |> Ash.Query.filter(email == ^email and purpose == ^purpose)
    |> Ash.bulk_destroy!(:destroy, %{}, return_errors?: true)

    LoginCode
    |> Ash.Changeset.for_create(:create, %{
      email: email,
      purpose: purpose,
      code_hash: digest(email, code),
      expires_at: DateTime.add(DateTime.utc_now(), @lifetime_seconds)
    })
    |> Ash.create()
    |> case do
      {:ok, _} -> {:ok, code}
      error -> error
    end
  end

  @doc """
  Sends a code to `email` if email codes are enabled. The reply never reveals
  whether the address belongs to a user.
  """
  def deliver(email) do
    if Methods.enabled?(:email_code) do
      with {:ok, code} <- issue(email, :email) do
        Refmd.Accounts.Email.login_code(email, code) |> Refmd.Mailer.deliver()
      end
    end

    :ok
  end

  @doc """
  Verifies a code and returns the user, registering one for an email code if
  registration allows it. Operator codes sign in existing users only.
  """
  @spec verify(String.t(), String.t()) :: {:ok, User.t()} | :error
  def verify(email, code) when is_binary(email) and is_binary(code) do
    now = DateTime.utc_now()

    candidates =
      LoginCode
      |> Ash.Query.filter(email == ^email and expires_at > ^now and attempts < @max_attempts)
      |> Ash.read!()

    expected = digest(email, String.trim(code))

    case Enum.find(candidates, &Plug.Crypto.secure_compare(&1.code_hash, expected)) do
      nil ->
        Enum.each(candidates, &(&1 |> Ash.Changeset.for_update(:record_attempt) |> Ash.update!()))
        :error

      found ->
        Ash.destroy!(found)
        user_for(email, found.purpose)
    end
  end

  def verify(_email, _code), do: :error

  defp user_for(email, :operator) do
    case Refmd.Accounts.get_user_by_email(email, authorize?: false) do
      {:ok, user} -> {:ok, user}
      _ -> :error
    end
  end

  defp user_for(email, :email) do
    case Refmd.Accounts.register_without_password(email, authorize?: false) do
      {:ok, user} -> {:ok, user}
      _ -> :error
    end
  end

  defp digest(email, code) do
    {:ok, secret} = Application.fetch_env(:refmd, :token_signing_secret)
    normalized = email |> to_string() |> String.downcase()
    :crypto.mac(:hmac, :sha256, secret, normalized <> <<0>> <> code)
  end
end
