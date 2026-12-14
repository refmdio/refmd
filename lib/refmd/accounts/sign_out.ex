defmodule Refmd.Accounts.SignOut do
  @moduledoc """
  Signing out everywhere: every session and token a user holds stops working,
  and their connections close. Devices that were removed from the account
  stop receiving data this way (threat model, N18).
  """

  import Ecto.Query

  alias Refmd.Accounts
  alias Refmd.Accounts.{Dbsc, Token}
  alias Refmd.Repo

  @doc "Whether a credential issued at `issued_ms` predates the user's sign-out."
  @spec revoked?(Refmd.Accounts.User.t(), integer() | nil) :: boolean()
  def revoked?(%{signed_out_at: nil}, _issued_ms), do: false
  def revoked?(_user, nil), do: true

  def revoked?(%{signed_out_at: signed_out_at}, issued_ms),
    do: issued_ms < DateTime.to_unix(signed_out_at, :millisecond)

  @doc "The PubSub disconnect topic for a user's sockets."
  @spec user_topic(Ecto.UUID.t()) :: String.t()
  def user_topic(user_id), do: "user_socket:" <> user_id

  @doc "Signs a user out everywhere."
  def everywhere(user) do
    {:ok, user} = Accounts.sign_out_everywhere(user)

    # Stored session tokens and DBSC bindings are revoked as well, so browser sessions end.
    subject = "user?id=#{user.id}"
    from(t in Token, where: t.subject == ^subject) |> Repo.delete_all()
    Dbsc.revoke_all_for_user(user.id)

    topic = user_topic(user.id)

    Phoenix.PubSub.broadcast(Refmd.PubSub, topic, %Phoenix.Socket.Broadcast{
      topic: topic,
      event: "disconnect",
      payload: %{}
    })

    {:ok, user}
  end
end
