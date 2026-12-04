defmodule Refmd.Accounts.Email do
  @moduledoc "Emails sent for login and invitations."

  import Swoosh.Email

  defp sender, do: Application.get_env(:refmd, :mail_sender, {"RefMD", "no-reply@localhost"})

  @doc "An email carrying a one-time login code."
  def login_code(email, code) do
    new()
    |> to(to_string(email))
    |> from(sender())
    |> subject("Your RefMD login code")
    |> text_body("""
    Your RefMD login code is #{code}.

    It is valid for 15 minutes. If you did not ask for it, you can ignore this email.
    """)
  end

  @doc "An email inviting someone without an account to a workspace."
  def invitation(email, url) do
    new()
    |> to(to_string(email))
    |> from(sender())
    |> subject("You are invited to a RefMD workspace")
    |> text_body("""
    A member of a RefMD workspace invited you to join it.

    Create your account at #{url}. Once you have an account, the member adds you
    to the workspace.
    """)
  end
end
