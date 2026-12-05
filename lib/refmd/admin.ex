defmodule Refmd.Admin do
  @moduledoc """
  Administration of a deployment from the command line (requirement
  F-ACCT-4), through `bin/refmd eval 'Refmd.Release.admin()' COMMAND` in a release or
  `mix refmd.admin COMMAND`.

      admin users
      admin disable user@example.com
      admin enable user@example.com
      admin sign-out user@example.com
      admin create-user user@example.com
      admin login-code user@example.com
      admin usage
      admin retention

  Every command prints its result and exits with a nonzero status on failure.
  """

  alias Refmd.Accounts
  alias Refmd.Accounts.User

  @doc "Runs a command given as a list of arguments; returns the exit status."
  @spec run([String.t()]) :: non_neg_integer()
  def run(["users"]) do
    User
    |> Ash.Query.sort(:inserted_at)
    |> Ash.read!(authorize?: false)
    |> Enum.each(fn user ->
      state = if user.disabled_at, do: "disabled", else: "enabled"

      account =
        if user.account_id, do: Base.url_encode64(user.account_id, padding: false), else: "-"

      IO.puts(
        Enum.join(
          [to_string(user.email), state, account, DateTime.to_iso8601(user.inserted_at)],
          "\t"
        )
      )
    end)

    0
  end

  def run(["disable", email]), do: change(email, :disable_user, "disabled")

  def run(["sign-out", email]) do
    case Accounts.get_user_by_email(email, authorize?: false) do
      {:ok, user} ->
        {:ok, _} = Refmd.Accounts.SignOut.everywhere(user)
        IO.puts("#{email} signed out everywhere.")
        0

      _ ->
        fail("No user has the email address #{email}.")
    end
  end

  def run(["enable", email]), do: change(email, :enable_user, "enabled")

  # Creates the user, which then signs in with an email code, a passkey, an
  # OpenID Connect provider, or an operator login code, even while
  # registration is restricted to invitations.
  def run(["create-user", email]) do
    User
    |> Ash.Changeset.for_create(:register_without_password, %{email: email},
      context: %{operator: true}
    )
    |> Ash.create(authorize?: false)
    |> case do
      {:ok, _} ->
        IO.puts("#{email} created.")
        0

      {:error, error} ->
        fail("Could not create #{email}: #{Exception.message(error)}")
    end
  end

  def run(["login-code", email]) do
    case Refmd.Release.login_code_for(email) do
      {:ok, code} ->
        IO.puts("Login code for #{email}: #{code}")
        IO.puts("Enter it at #{RefmdWeb.Endpoint.url()}/login/code within 15 minutes.")
        0

      {:error, :no_user} ->
        fail("No user has the email address #{email}.")
    end
  end

  def run(["usage"]) do
    import Ecto.Query

    from(s in "scopes",
      order_by: [desc: s.bytes],
      select: {s.kind, s.scope_id, s.bytes, s.creator}
    )
    |> Refmd.Repo.all()
    |> Enum.each(fn {kind, id, bytes, creator} ->
      usage = if kind == "workspace", do: Refmd.Sync.Quotas.workspace_usage(id), else: bytes
      creator = if creator, do: Base.url_encode64(creator, padding: false), else: "-"

      IO.puts(
        Enum.join(
          [kind, Base.url_encode64(id, padding: false), Integer.to_string(usage), creator],
          "\t"
        )
      )
    end)

    0
  end

  def run(["retention"]) do
    Refmd.Sync.Retention.run(DateTime.utc_now())
    IO.puts("Retention applied.")
    0
  end

  def run(_args) do
    IO.puts(:stderr, @moduledoc)
    2
  end

  defp change(email, action, done) do
    with {:ok, user} <- Accounts.get_user_by_email(email, authorize?: false),
         {:ok, _} <- apply(Accounts, action, [user, [authorize?: false]]) do
      if action == :disable_user, do: revoke_sessions(user)
      IO.puts("#{email} #{done}.")
      0
    else
      _ -> fail("No user has the email address #{email}.")
    end
  end

  # Ends the user's browser sessions and connected sockets at once; access
  # tokens are refused from now on because the user is disabled.
  defp revoke_sessions(user) do
    RefmdWeb.Endpoint.broadcast("user_socket:#{user.id}", "disconnect", %{})
  end

  defp fail(message) do
    IO.puts(:stderr, message)
    1
  end
end
