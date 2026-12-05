defmodule Refmd.Release do
  @moduledoc """
  Commands for operators of a release, run with `bin/refmd eval`:

      bin/refmd eval 'Refmd.Release.migrate()'
      bin/refmd eval 'Refmd.Release.gen_oauth_key()'
      bin/refmd eval 'Refmd.Release.admin()' users

  `gen_oauth_key/0` needs no configuration; the other commands need the
  deployment's environment (`docs/operations.md`).
  """

  @app :refmd

  @doc """
  Prints a new ML-DSA-87 key for signing access tokens, as the value of
  `REFMD_OAUTH_SIGNING_JWK`.
  """
  def gen_oauth_key do
    {:ok, _} = Application.ensure_all_started(:crypto)

    case Attesto.MLDSA.generate_key("ML-DSA-87") do
      {:ok, jwk} ->
        IO.puts(JSON.encode!(jwk))

      {:error, reason} ->
        IO.puts(:stderr, "ML-DSA-87 is not available: #{inspect(reason)}")
        System.halt(1)
    end
  end

  @doc "Runs the database migrations."
  def migrate do
    Application.load(@app)
    require_configuration()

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

  @doc """
  Runs an administration command given as the arguments after the
  expression, as `bin/refmd eval 'Refmd.Release.admin()' COMMAND ARGS...`,
  and exits with its status (`Refmd.Admin`).
  """
  def admin do
    Application.load(@app)
    require_configuration()
    {:ok, _} = Application.ensure_all_started(@app)
    System.halt(Refmd.Admin.run(System.argv()))
  end

  # Commands other than the key generator need the deployment's
  # configuration, which the runtime configuration reads only when
  # DATABASE_URL is set.
  defp require_configuration do
    if Application.get_env(@app, Refmd.Repo)[:url] == nil do
      IO.puts(:stderr, "DATABASE_URL and the deployment's other variables must be set.")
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
