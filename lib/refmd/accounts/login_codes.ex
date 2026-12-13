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
  @spec issue(
          String.t(),
          :email | :operator | :confirm | :delete_account | :password_reset | :email_change
        ) :: {:ok, String.t()} | {:error, term()}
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
  Issues a one-time operator login code for an existing user by email.
  """
  @spec issue_for_operator(String.t()) :: {:ok, String.t()} | {:error, :no_user | term()}
  def issue_for_operator(email) do
    case Refmd.Accounts.get_user_by_email(email) do
      {:ok, _user} -> issue(email, :operator)
      _ -> {:error, :no_user}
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
  Verifies a code issued for a specific `purpose` (such as `:delete_account`,
  `:password_reset`, or `:email_change`), consuming it on success.
  """
  @spec verify_purpose(
          String.t(),
          String.t(),
          :delete_account | :password_reset | :email_change
        ) :: :ok | :error
  def verify_purpose(email, code, purpose)
      when is_binary(email) and is_binary(code) and is_atom(purpose) do
    case consume_code(email, code, [Atom.to_string(purpose)]) do
      {:ok, _purpose} -> :ok
      :error -> :error
    end
  end

  def verify_purpose(_email, _code, _purpose), do: :error

  @doc """
  Verifies a code and returns the user, registering one for an email code if
  registration allows it. Operator codes sign in existing users only.
  """
  @spec verify(String.t(), String.t()) :: {:ok, User.t()} | :error
  def verify(email, code) when is_binary(email) and is_binary(code) do
    case consume_code(email, code, ["email", "operator", "confirm"]) do
      {:ok, purpose} -> user_for(email, String.to_existing_atom(purpose))
      :error -> :error
    end
  end

  def verify(_email, _code), do: :error

  # Each guess first consumes an attempt of every live login code of the
  # address matching `purposes` in one statement, so concurrent guesses cannot
  # exceed the attempt limit.
  defp consume_code(email, code, purposes) do
    expected = digest(email, String.trim(code))

    %{rows: rows} =
      Refmd.Repo.query!(
        """
        UPDATE login_codes SET attempts = attempts + 1
        WHERE lower(email::text) = lower($1)
          AND purpose = ANY($2)
          AND expires_at > now()
          AND attempts < $3
        RETURNING id, code_hash, purpose
        """,
        [to_string(email), purposes, @max_attempts]
      )

    case Enum.find(rows, fn [_id, hash, _purpose] ->
           Plug.Crypto.secure_compare(hash, expected)
         end) do
      nil ->
        :error

      [id, _hash, purpose] ->
        %{num_rows: deleted} = Refmd.Repo.query!("DELETE FROM login_codes WHERE id = $1", [id])
        if deleted == 1, do: {:ok, purpose}, else: :error
    end
  end

  defp user_for(email, :operator) do
    with {:ok, user} <- Refmd.Accounts.get_user_by_email(email, authorize?: false) do
      confirm(user, false)
    else
      _ -> :error
    end
  end

  # The code proves the address of the registrant who chose the password.
  defp user_for(email, :confirm) do
    with {:ok, user} <- Refmd.Accounts.get_user_by_email(email, authorize?: false) do
      confirm(user, true)
    else
      _ -> :error
    end
  end

  defp user_for(email, :email) do
    with {:ok, user} <- Refmd.Accounts.register_without_password(email, authorize?: false) do
      confirm(user, false)
    else
      _ -> :error
    end
  end

  defp confirm(%{confirmed_at: %DateTime{}} = user, _keep_password), do: {:ok, user}

  defp confirm(user, keep_password) do
    case Refmd.Accounts.confirm_user(user, keep_password, authorize?: false) do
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
