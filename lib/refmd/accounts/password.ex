defmodule Refmd.Accounts.Password do
  @moduledoc """
  Password policy checks, updates, reset, and removal for user accounts.
  """

  alias Refmd.Accounts
  alias Refmd.Accounts.{Email, LoginCodes, Methods, SignOut, User}

  @min_length 12

  @doc "Authenticates a user with email and password."
  @spec sign_in(String.t(), String.t()) :: {:ok, User.t()} | :error
  def sign_in(email, password) do
    User
    |> Ash.Query.for_read(:sign_in_with_password, %{email: email, password: password})
    |> Ash.read_one()
    |> case do
      {:ok, %User{} = user} -> {:ok, user}
      _ -> :error
    end
  end

  @doc """
  Registers an unconfirmed user with a password and emails a confirmation code.
  Any prior unconfirmed registration for the same email is replaced.
  """
  @spec register(String.t(), String.t(), String.t()) :: {:ok, User.t()} | {:error, term()}
  def register(email, password, confirmation) do
    changeset =
      Ash.Changeset.for_create(User, :register_with_password, %{
        email: email,
        password: password,
        password_confirmation: confirmation
      })

    with true <- Methods.enabled?(:password),
         :ok <- discard_unconfirmed(email),
         {:ok, user} <- Ash.create(changeset),
         {:ok, code} <- LoginCodes.issue(email, :confirm) do
      email |> Email.confirmation(code) |> Refmd.Mailer.deliver()
      {:ok, user}
    else
      false -> {:error, :forbidden}
      {:error, error} -> {:error, error}
    end
  end

  defp discard_unconfirmed(email) do
    case Accounts.get_user_by_email(email, authorize?: false) do
      {:ok, %User{confirmed_at: nil} = user} ->
        Ash.destroy!(user, authorize?: false)
        :ok

      _ ->
        :ok
    end
  end

  @doc """
  Sets a password for a user without one, or replaces an existing password
  after verifying either `current` password or an emailed `reset_code`.
  Signs out other sessions upon password change.
  """
  @spec change(User.t(), term(), term(), term(), term()) ::
          {:ok, User.t()}
          | {:error,
             :forbidden
             | :invalid_password
             | :password_too_short
             | :password_mismatch
             | :current_password_invalid
             | :invalid_code}
  def change(%User{} = user, password, confirmation, current, reset_code \\ nil) do
    with :ok <- check_policy(password, confirmation),
         :ok <- verify_existing_password_or_code(user, current, reset_code),
         {:ok, updated} <-
           Accounts.set_password(user, password, confirmation, authorize?: false) do
      {:ok, updated} = SignOut.everywhere(updated)
      {:ok, updated}
    end
  end

  @doc """
  Emails a one-time password reset code to `email` if password login is enabled
  and a confirmed user exists. Always returns `:ok` (or `{:error, :rate_limited}`
  for signed-in requests) without revealing whether an address exists.
  """
  @spec request_reset_code(String.t(), keyword()) :: :ok | {:error, :rate_limited | :forbidden}
  def request_reset_code(email, opts \\ []) when is_binary(email) do
    address = String.trim(email)
    reveal_rate_limit? = Keyword.get(opts, :reveal_rate_limit, false)

    cond do
      not Methods.enabled?(:password) ->
        if reveal_rate_limit?, do: {:error, :forbidden}, else: :ok

      address == "" ->
        :ok

      true ->
        case Refmd.RateLimit.hit("password_reset:" <> String.downcase(address), 600_000, 5) do
          {:allow, _} ->
            case Accounts.get_user_by_email(address, authorize?: false) do
              {:ok, %User{confirmed_at: %DateTime{}, disabled_at: nil}} ->
                with {:ok, code} <- LoginCodes.issue(address, :password_reset) do
                  Email.password_reset_code(address, code) |> Refmd.Mailer.deliver()
                end

              _ ->
                :ok
            end

            :ok

          {:deny, _} ->
            if reveal_rate_limit?, do: {:error, :rate_limited}, else: :ok
        end
    end
  end

  @doc """
  Resets the password for `email` using a `:password_reset` verification code,
  signs out all existing sessions, and returns the updated user.
  """
  @spec reset_with_code(String.t(), String.t(), term(), term()) ::
          {:ok, User.t()}
          | {:error,
             :forbidden
             | :invalid_password
             | :password_too_short
             | :password_mismatch
             | :invalid_code}
  def reset_with_code(email, code, password, confirmation) when is_binary(email) do
    with :ok <- check_policy(password, confirmation),
         {:ok, %User{confirmed_at: %DateTime{}, disabled_at: nil} = user} <-
           Accounts.get_user_by_email(email, authorize?: false),
         :ok <- LoginCodes.verify_purpose(to_string(user.email), code, :password_reset),
         {:ok, updated} <-
           Accounts.set_password(user, password, confirmation, authorize?: false) do
      {:ok, updated} = SignOut.everywhere(updated)
      {:ok, updated}
    else
      {:error, reason}
      when reason in [:forbidden, :invalid_password, :password_too_short, :password_mismatch] ->
        {:error, reason}

      _ ->
        {:error, :invalid_code}
    end
  end

  @doc "Removes the user's password if another enabled sign-in method remains."
  @spec remove(User.t()) :: {:ok, User.t()} | {:error, :no_password | :last_method}
  def remove(%User{} = user) do
    cond do
      not has_password?(user) ->
        {:error, :no_password}

      true ->
        with :ok <- Methods.can_remove_method?(user, :password),
             {:ok, updated} <- Accounts.clear_password(user, authorize?: false) do
          {:ok, updated}
        end
    end
  end

  defp check_policy(password, confirmation) do
    cond do
      not Methods.enabled?(:password) ->
        {:error, :forbidden}

      not is_binary(password) or not is_binary(confirmation) ->
        {:error, :invalid_password}

      String.length(password) < @min_length ->
        {:error, :password_too_short}

      password != confirmation ->
        {:error, :password_mismatch}

      true ->
        :ok
    end
  end

  defp verify_existing_password_or_code(user, current, reset_code) do
    cond do
      not has_password?(user) ->
        :ok

      is_binary(reset_code) and String.trim(reset_code) != "" ->
        case LoginCodes.verify_purpose(to_string(user.email), reset_code, :password_reset) do
          :ok -> :ok
          :error -> {:error, :invalid_code}
        end

      valid_current?(current, user.hashed_password) ->
        :ok

      true ->
        {:error, :current_password_invalid}
    end
  end

  @doc "Whether `user` currently has a password set."
  @spec has_password?(User.t()) :: boolean()
  def has_password?(%User{hashed_password: hashed}),
    do: is_binary(hashed) and hashed != ""

  @doc "Whether `password` matches the stored `hashed` password."
  @spec valid?(term(), String.t()) :: boolean()
  def valid?(password, hashed) when is_binary(password) and is_binary(hashed) do
    strategy = AshAuthentication.Info.strategy!(User, :password)
    strategy.hash_provider.valid?(password, hashed)
  end

  def valid?(_, _), do: false

  defp valid_current?(current, hashed), do: valid?(current, hashed)
end
