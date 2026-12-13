defmodule Mix.Tasks.Refmd.LoginCode do
  @shortdoc "Issues a one-time login code for a user"

  @moduledoc """
  Issues a one-time login code for an existing user who has lost every login
  method, and prints it:

      mix refmd.login_code user@example.com

  In a release, run `bin/refmd eval 'Refmd.Release.login_code("user@example.com")'`.
  """

  use Mix.Task

  @requirements ["app.start"]

  @impl true
  def run([email]) do
    case Refmd.Accounts.LoginCodes.issue_for_operator(email) do
      {:ok, code} ->
        Mix.shell().info("Login code for #{email}: #{code}")
        Mix.shell().info("Enter it at #{RefmdWeb.Endpoint.url()}/login/code within 15 minutes.")

      {:error, :no_user} ->
        Mix.raise("No user has the email address #{email}.")
    end
  end

  def run(_args), do: Mix.raise("Usage: mix refmd.login_code EMAIL")
end
