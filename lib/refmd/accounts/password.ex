defmodule Refmd.Accounts.Password do
  @moduledoc """
  Password policy checks and update orchestration for signed-in users.
  """

  alias Refmd.Accounts
  alias Refmd.Accounts.{Methods, User}

  @min_length 12

  @doc """
  Sets a password for a user without one, or replaces an existing password
  after verifying `current`.
  """
  @spec change(User.t(), term(), term(), term()) ::
          {:ok, User.t()}
          | {:error,
             :forbidden
             | :invalid_password
             | :password_too_short
             | :password_mismatch
             | :current_password_invalid}
  def change(%User{} = user, password, confirmation, current) do
    cond do
      not Methods.enabled?(:password) ->
        {:error, :forbidden}

      not is_binary(password) or not is_binary(confirmation) ->
        {:error, :invalid_password}

      String.length(password) < @min_length ->
        {:error, :password_too_short}

      password != confirmation ->
        {:error, :password_mismatch}

      has_password?(user) and not valid_current?(current, user.hashed_password) ->
        {:error, :current_password_invalid}

      true ->
        case Accounts.set_password(user, password, confirmation, authorize?: false) do
          {:ok, updated} -> {:ok, updated}
          {:error, _} -> {:error, :invalid_password}
        end
    end
  end

  defp has_password?(%User{hashed_password: hashed}),
    do: is_binary(hashed) and hashed != ""

  defp valid_current?(current, hashed) when is_binary(current) do
    strategy = AshAuthentication.Info.strategy!(User, :password)
    strategy.hash_provider.valid?(current, hashed)
  end

  defp valid_current?(_, _), do: false
end
