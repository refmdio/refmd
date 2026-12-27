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
      admin delete-user user@example.com [--force]
      admin delete-workspace <workspace_id>
      admin clear-password user@example.com
      admin change-email old@example.com new@example.com
      admin workspaces [user@example.com]
      admin login-code user@example.com
      admin usage
      admin retention
      admin federation block <server> [reason]
      admin federation unblock <server>
      admin federation blocked

  Every command prints its result and exits with a nonzero status on failure.
  """

  alias Refmd.Accounts

  @doc "Runs a command given as a list of arguments; returns the exit status."
  @spec run([String.t()]) :: non_neg_integer()
  def run(["users"]) do
    Accounts.list_users()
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
    case Accounts.get_user_by_email(email) do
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
    case Accounts.register_without_password(email, operator: true) do
      {:ok, _} ->
        IO.puts("#{email} created.")
        0

      {:error, changeset} ->
        fail("Could not create #{email}: #{format_errors(changeset)}")
    end
  end

  def run(["login-code", email]) do
    case Refmd.Accounts.LoginCodes.issue_for_operator(email) do
      {:ok, code} ->
        base_url =
          Application.get_env(:refmd, :public_url, "http://localhost:4000")
          |> String.trim_trailing("/")

        IO.puts("Login code for #{email}: #{code}")
        IO.puts("Enter it at #{base_url}/login/code within 15 minutes.")
        0

      {:error, :no_user} ->
        fail("No user has the email address #{email}.")
    end
  end

  def run(["usage"]) do
    scopes = Refmd.Sync.Quotas.list_scopes()
    workspace_ids = for {"workspace", id, _, _, _} <- scopes, do: id
    chunks = Refmd.Sync.Quotas.chunk_bytes_by_workspace(workspace_ids)

    Enum.each(scopes, fn {kind, id, bytes, creator, _deleted_at} ->
      usage = if kind == "workspace", do: bytes + Map.get(chunks, id, 0), else: bytes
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

  def run(["delete-user", email]), do: delete_user(email, false)
  def run(["delete-user", email, "--force"]), do: delete_user(email, true)

  def run(["delete-workspace", encoded]) do
    case Base.url_decode64(encoded, padding: false) do
      {:ok, <<_::128>> = workspace} ->
        Refmd.Sync.Retention.purge_workspace(workspace)
        IO.puts("Workspace #{encoded} purged.")
        0

      _ ->
        fail("Invalid workspace id: #{encoded}")
    end
  end

  def run(["clear-password", email]) do
    with {:ok, user} <- Accounts.get_user_by_email(email),
         {:ok, user} <- Accounts.clear_password(user),
         {:ok, _} <- Refmd.Accounts.SignOut.everywhere(user) do
      IO.puts("Password cleared for #{email} and all sessions signed out.")
      0
    else
      _ -> fail("No user has the email address #{email}.")
    end
  end

  def run(["change-email", old_email, new_email]) do
    with {:ok, user} <- Accounts.get_user_by_email(old_email),
         {:ok, _} <- Accounts.change_email(user, new_email) do
      IO.puts("#{old_email} changed to #{new_email}.")
      0
    else
      {:error, :not_found} ->
        fail("No user has the email address #{old_email}.")

      {:error, changeset} ->
        fail("Could not change email: #{format_errors(changeset)}")
    end
  end

  def run(["workspaces"]), do: list_workspaces(nil)
  def run(["workspaces", email]), do: list_workspaces(email)

  def run(["federation", "blocked"]) do
    Refmd.Federation.Blocklist.list()
    |> Enum.each(fn entry ->
      reason = entry.reason || "-"

      IO.puts(
        Enum.join([entry.server_name, reason, DateTime.to_iso8601(entry.inserted_at)], "\t")
      )
    end)

    0
  end

  def run(["federation", "block", server | reason_parts]) do
    reason =
      case Enum.join(reason_parts, " ") do
        "" -> nil
        text -> text
      end

    case Refmd.Federation.Blocklist.block(server, reason) do
      {:ok, entry} ->
        IO.puts("Blocked federation server #{entry.server_name}.")
        0

      {:error, reason} ->
        fail("Could not block #{server}: #{inspect(reason)}")
    end
  end

  def run(["federation", "unblock", server]) do
    case Refmd.Federation.Blocklist.unblock(server) do
      :ok ->
        IO.puts("Unblocked federation server #{String.downcase(String.trim(server))}.")
        0

      {:error, :not_found} ->
        fail("Server #{server} is not in the dynamic blocklist.")
    end
  end

  def run(_args) do
    IO.puts(:stderr, @moduledoc)
    2
  end

  defp delete_user(email, force?) do
    case Accounts.get_user_by_email(email) do
      {:ok, user} ->
        case Refmd.Accounts.Deletion.delete(user, reauth: :operator, force: force?) do
          :ok ->
            IO.puts("#{email} deleted.")
            0

          {:error, {:blocking_workspaces, workspaces}} ->
            encoded = Enum.map_join(workspaces, ", ", &Base.url_encode64(&1, padding: false))

            fail(
              "#{email} is the sole owner of shared workspace(s): #{encoded}. Re-run with --force to purge them."
            )
        end

      _ ->
        fail("No user has the email address #{email}.")
    end
  end

  defp list_workspaces(nil) do
    workspaces =
      Refmd.Sync.Quotas.list_scopes()
      |> Enum.filter(fn {kind, _, _, _, _} -> kind == "workspace" end)

    chunks =
      workspaces
      |> Enum.map(&elem(&1, 1))
      |> Refmd.Sync.Quotas.chunk_bytes_by_workspace()

    Enum.each(workspaces, fn {_kind, id, bytes, creator, deleted_at} ->
      usage = bytes + Map.get(chunks, id, 0)
      creator = if creator, do: Base.url_encode64(creator, padding: false), else: "-"
      state = if deleted_at, do: "deleted", else: "active"

      IO.puts(
        Enum.join(
          [Base.url_encode64(id, padding: false), state, Integer.to_string(usage), creator],
          "\t"
        )
      )
    end)

    0
  end

  defp list_workspaces(email) do
    case Accounts.get_user_by_email(email) do
      {:ok, %{account_id: <<_::128>> = account}} ->
        workspace_ids = Refmd.Sync.Memberships.list(account)
        by_ws = Refmd.Sync.Quotas.workspaces_usage_and_creators(workspace_ids)

        Enum.each(workspace_ids, fn id ->
          usage = Map.get(by_ws, id, %{bytes_used: 0}).bytes_used
          owners = Refmd.Sync.Memberships.owners(id)
          role = if account in owners, do: "owner", else: "member"

          IO.puts(
            Enum.join(
              [Base.url_encode64(id, padding: false), role, Integer.to_string(usage)],
              "\t"
            )
          )
        end)

        0

      {:ok, _} ->
        0

      _ ->
        fail("No user has the email address #{email}.")
    end
  end

  defp change(email, action, done) do
    with {:ok, user} <- Accounts.get_user_by_email(email),
         {:ok, user} <- apply(Accounts, action, [user]) do
      if action == :disable_user, do: {:ok, _} = Refmd.Accounts.SignOut.everywhere(user)
      IO.puts("#{email} #{done}.")
      0
    else
      _ -> fail("No user has the email address #{email}.")
    end
  end

  defp format_errors(%Ecto.Changeset{} = changeset) do
    changeset
    |> Ecto.Changeset.traverse_errors(fn {msg, opts} ->
      Regex.replace(~r"%{(\w+)}", msg, fn _, key ->
        opts |> Keyword.get(String.to_existing_atom(key), key) |> to_string()
      end)
    end)
    |> Enum.map_join(", ", fn {field, msgs} -> "#{field} #{Enum.join(msgs, ", ")}" end)
  end

  defp format_errors(other), do: inspect(other)

  defp fail(message) do
    IO.puts(:stderr, message)
    1
  end
end
