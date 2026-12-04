defmodule Refmd.AuthZ.PrincipalStore do
  @moduledoc """
  Access tokens describe users. A token's subject is `usr_` followed by the
  user identifier.
  """

  @behaviour AttestoPhoenix.PrincipalStore

  @prefix "usr_"

  @doc "The token subject of a user identifier."
  def subject(user_id), do: @prefix <> user_id

  @doc "The user identifier of a token subject."
  def user_id(@prefix <> user_id), do: {:ok, user_id}
  def user_id(_subject), do: :error

  @impl true
  def principal_kinds do
    [%Attesto.PrincipalKind{claim_value: "user", sub_prefix: @prefix, required_claims: []}]
  end

  @impl true
  def load_principal(subject) do
    with {:ok, user_id} <- user_id(subject),
         {:ok, user} <- Refmd.Accounts.get_user(user_id) do
      {:ok, user}
    else
      _ -> {:error, :not_found}
    end
  end

  @impl true
  def build_principal(_client, subject, scope) do
    case load_principal(subject) do
      {:ok, _user} -> %{kind: "user", sub: subject, scopes: scope}
      {:error, _} -> {:error, :access_denied}
    end
  end

  # A refresh is refused once the user no longer exists.
  @impl true
  def build_refresh_principal(_client, %{subject: subject, scope: scope}) do
    case load_principal(subject) do
      {:ok, _user} -> %{kind: "user", sub: subject, scopes: scope}
      {:error, _} -> {:error, :invalid_grant}
    end
  end
end
