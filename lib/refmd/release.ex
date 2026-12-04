defmodule Refmd.Release do
  @moduledoc """
  Commands for operators of a release, run with `bin/refmd eval`:

      bin/refmd eval 'Refmd.Release.migrate()'
      bin/refmd eval 'Refmd.Release.login_code("user@example.com")'
  """

  @app :refmd

  @doc "Runs the database migrations."
  def migrate do
    Application.load(@app)

    for repo <- Application.fetch_env!(@app, :ecto_repos) do
      {:ok, _, _} = Ecto.Migrator.with_repo(repo, &Ecto.Migrator.run(&1, :up, all: true))
    end
  end

  @doc """
  Issues a one-time login code for an existing user who has lost every login
  method (requirement F-ACCT-2), and prints it with the page to enter it on.
  The code is valid for 15 minutes.
  """
  def login_code(email) do
    {:ok, _} = Application.ensure_all_started(@app)

    case login_code_for(email) do
      {:ok, code} ->
        IO.puts("Login code for #{email}: #{code}")
        IO.puts("Enter it at #{RefmdWeb.Endpoint.url()}/login/code within 15 minutes.")

      {:error, :no_user} ->
        IO.puts(:stderr, "No user has the email address #{email}.")
        System.halt(1)
    end
  end

  @doc false
  def login_code_for(email) do
    case Refmd.Accounts.get_user_by_email(email) do
      {:ok, _user} -> Refmd.Accounts.LoginCodes.issue(email, :operator)
      _ -> {:error, :no_user}
    end
  end
end
