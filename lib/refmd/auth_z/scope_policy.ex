defmodule Refmd.AuthZ.ScopePolicy do
  @moduledoc """
  The one scope, `refmd`, grants a client the user's access to the server's
  API. `offline_access` additionally grants a refresh token.
  """

  @behaviour AttestoPhoenix.ScopePolicy

  @scopes ["refmd", "offline_access"]

  @doc "The supported scopes."
  def scopes, do: @scopes

  @impl true
  def authorize_scope(_client, requested) do
    if requested != [] and Enum.all?(requested, &(&1 in @scopes)),
      do: {:ok, requested},
      else: {:error, :invalid_scope}
  end
end
