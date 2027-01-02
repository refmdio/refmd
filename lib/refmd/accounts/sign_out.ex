defmodule Refmd.Accounts.SignOut do
  @moduledoc """
  Signing out everywhere: every session and token a user holds stops working,
  and their connections close. Devices that were removed from the account
  stop receiving data this way (threat model, N18).
  """

  alias Refmd.Accounts
  alias Refmd.Accounts.{Tokens, User}

  @doc "Whether a credential issued at `issued_ms` predates the user's sign-out."
  @spec revoked?(User.t(), integer() | nil) :: boolean()
  defdelegate revoked?(user, issued_ms), to: User

  @doc "The PubSub disconnect topic for a user's sockets."
  @spec user_topic(Ecto.UUID.t()) :: String.t()
  def user_topic(user_id), do: "user_socket:" <> user_id

  @doc "Signs a user out everywhere."
  def everywhere(user) do
    {:ok, user} = Accounts.sign_out_everywhere(user)

    # Stored session tokens, DBSC bindings, and OAuth refresh families are
    # revoked as well so browser and OAuth sessions end immediately.
    Tokens.revoke_all_for_user(user.id)

    {:ok, _} =
      AttestoPhoenix.Store.EctoRefreshStore.revoke_families(
        subject: Refmd.OAuth.PrincipalStore.subject(user.id)
      )

    topic = user_topic(user.id)

    Phoenix.PubSub.broadcast(Refmd.PubSub, topic, %Phoenix.Socket.Broadcast{
      topic: topic,
      event: "disconnect",
      payload: %{}
    })

    {:ok, user}
  end
end
