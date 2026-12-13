defmodule Refmd.Accounts.SignOut do
  @moduledoc """
  Signing out everywhere: every session and token a user holds stops working,
  and their connections close. Devices that were removed from the account
  stop receiving data this way (threat model, N18).
  """

  @doc "Whether a credential issued at `issued_ms` predates the user's sign-out."
  @spec revoked?(Refmd.Accounts.User.t(), integer() | nil) :: boolean()
  def revoked?(%{signed_out_at: nil}, _issued_ms), do: false
  def revoked?(_user, nil), do: true

  def revoked?(%{signed_out_at: signed_out_at}, issued_ms),
    do: issued_ms < DateTime.to_unix(signed_out_at, :millisecond)

  @doc "Signs a user out everywhere."
  def everywhere(user) do
    {:ok, user} = Refmd.Accounts.sign_out_everywhere(user, authorize?: false)

    # Stored session tokens are revoked as well, so browser sessions end.
    strategy = AshAuthentication.Info.strategy!(Refmd.Accounts.User, :log_out_everywhere)
    :ok = AshAuthentication.Strategy.action(strategy, :log_out_everywhere, %{user: user})

    topic = "user_socket:" <> user.id

    Phoenix.PubSub.broadcast(Refmd.PubSub, topic, %Phoenix.Socket.Broadcast{
      topic: topic,
      event: "disconnect",
      payload: %{}
    })

    {:ok, user}
  end
end
