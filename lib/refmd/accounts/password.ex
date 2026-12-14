defmodule Refmd.Accounts.Password do
  @moduledoc """
  Password policy checks, sign-in, updates, reset, and removal for user
  accounts.
  """

  alias Refmd.Accounts
  alias Refmd.Accounts.{Config, Email, LoginCodes, Methods, SignOut, User}

  @min_length 12

  @doc "Authenticates a confirmed, active user with email and password."
  @spec sign_in(String.t(), String.t()) :: {:ok, User.t()} | :error
  def sign_in(email, password) when is_binary(email) and is_binary(password) do
    case Accounts.get_user_by_email(email) do
      {:ok, %User{disabled_at: nil, confirmed_at: %DateTime{}, hashed_password: hashed} = user}
      when is_binary(hashed) and hashed != "" ->
        if Argon2.verify_pass(password, hashed), do: {:ok, user}, else: :error

      _ ->
        Argon2.no_user_verify()
        :error
    end
  end

  def sign_in(_email, _password), do: :error

  @doc """
  Registers an unconfirmed user with a password and emails a confirmation code.
  Any prior unconfirmed registration for the same email is replaced.
  """
  @spec register(String.t(), String.t(), String.t()) :: {:ok, User.t()} | {:error, term()}
  def register(email, password, confirmation) do
    with true <- Config.enabled?(:password),
         :ok <- discard_unconfirmed(email),
         {:ok, user} <- Accounts.register_with_password(email, password, confirmation),
         {:ok, code} <- LoginCodes.issue(email, :confirm) do
      email |> Email.confirmation(code) |> Refmd.Mailer.deliver()
      {:ok, user}
    else
      false -> {:error, :forbidden}
      {:error, error} -> {:error, error}
    end
  end

  defp discard_unconfirmed(email) do
    case Accounts.get_user_by_email(email) do
      {:ok, %User{confirmed_at: nil} = user} ->
        Accounts.delete_user!(user)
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
         {:ok, updated} <- Accounts.set_password(user, password, confirmation) do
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
      not Config.enabled?(:password) ->
        if reveal_rate_limit?, do: {:error, :forbidden}, else: :ok

      address == "" ->
        :ok

      true ->
        case Refmd.RateLimit.hit("password_reset:" <> String.downcase(address), 600_000, 5) do
          {:allow, _} ->
            case Accounts.get_user_by_email(address) do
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
           Accounts.get_user_by_email(email),
         :ok <- LoginCodes.verify_purpose(user.email, code, :password_reset),
         {:ok, updated} <- Accounts.set_password(user, password, confirmation) do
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
    if not has_password?(user) do
      {:error, :no_password}
    else
      with :ok <- Methods.can_remove_method?(user, :password),
           {:ok, updated} <- Accounts.clear_password(user) do
        {:ok, updated}
      end
    end
  end

  defp check_policy(password, confirmation) do
    cond do
      not Config.enabled?(:password) ->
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
        case LoginCodes.verify_purpose(user.email, reset_code, :password_reset) do
          :ok -> :ok
          :error -> {:error, :invalid_code}
        end

      valid?(current, user.hashed_password) ->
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
  @spec valid?(term(), String.t() | nil) :: boolean()
  def valid?(password, hashed)
      when is_binary(password) and is_binary(hashed) and hashed != "" do
    Argon2.verify_pass(password, hashed)
  end

  def valid?(_, _), do: false
end
