defmodule Refmd.Accounts.EmailChange do
  @moduledoc """
  Two-step verified email address change for signed-in users:
  1. Request sends an 8-digit confirmation code to the new address.
  2. Confirm verifies the code (and current password when set), updates the
     user's email, and sends a security notice to the previous address.
  """

  alias Refmd.Accounts
  alias Refmd.Accounts.{Email, LoginCodes, User}

  @doc "Requests changing `user`'s email address to `new_email`."
  @spec request(User.t(), term()) ::
          :ok | {:error, :invalid_email | :same_email | :email_taken | :rate_limited}
  def request(%User{email: current_email} = _user, new_email) when is_binary(new_email) do
    target = String.trim(new_email)
    current = to_string(current_email)

    cond do
      not valid_email?(target) ->
        {:error, :invalid_email}

      String.downcase(target) == String.downcase(current) ->
        {:error, :same_email}

      email_in_use?(target) ->
        {:error, :email_taken}

      true ->
        key = "email_change:" <> String.downcase(current)

        case Refmd.RateLimit.hit(key, 600_000, 5) do
          {:allow, _} ->
            with {:ok, code} <- LoginCodes.issue(target, :email_change) do
              Email.email_change_code(target, code) |> Refmd.Mailer.deliver()
              :ok
            end

          {:deny, _} ->
            {:error, :rate_limited}
        end
    end
  end

  def request(_user, _new_email), do: {:error, :invalid_email}

  @doc "Confirms changing `user`'s email address to `new_email` using `code`."
  @spec confirm(User.t(), term(), term(), term()) ::
          {:ok, User.t()}
          | {:error,
             :invalid_email
             | :same_email
             | :email_taken
             | :invalid_code
             | :current_password_invalid}
  def confirm(user, new_email, code, current_password \\ nil)

  def confirm(%User{email: current_email} = user, new_email, code, current_password)
      when is_binary(new_email) and is_binary(code) do
    target = String.trim(new_email)
    old_email = to_string(current_email)

    cond do
      not valid_email?(target) ->
        {:error, :invalid_email}

      String.downcase(target) == String.downcase(old_email) ->
        {:error, :same_email}

      not verify_password_if_set(user, current_password) ->
        {:error, :current_password_invalid}

      email_in_use?(target) ->
        {:error, :email_taken}

      LoginCodes.verify_purpose(target, code, :email_change) != :ok ->
        {:error, :invalid_code}

      true ->
        case Accounts.change_email(user, target, authorize?: false) do
          {:ok, updated} ->
            Email.email_changed_notice(old_email, target) |> Refmd.Mailer.deliver()
            {:ok, updated}

          {:error, _} ->
            {:error, :email_taken}
        end
    end
  end

  def confirm(_user, _new_email, _code, _current_password), do: {:error, :invalid_code}

  defp valid_email?(address) do
    case String.split(address, "@") do
      [local, domain] ->
        local != "" and domain != "" and String.contains?(domain, ".") and
          not String.contains?(address, " ") and String.length(address) <= 254

      _ ->
        false
    end
  end

  defp email_in_use?(address) do
    match?({:ok, %User{}}, Accounts.get_user_by_email(address, authorize?: false))
  end

  defp verify_password_if_set(%User{hashed_password: hashed}, current_password)
       when is_binary(hashed) and hashed != "" do
    if is_binary(current_password) do
      strategy = AshAuthentication.Info.strategy!(User, :password)
      strategy.hash_provider.valid?(current_password, hashed)
    else
      false
    end
  end

  defp verify_password_if_set(_user, _current_password), do: true
end
