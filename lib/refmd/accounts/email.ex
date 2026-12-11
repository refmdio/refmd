defmodule Refmd.Accounts.Email do
  @moduledoc "Emails sent for login, invitations, and account security notices."

  use Gettext, backend: RefmdWeb.Gettext

  import Swoosh.Email

  defp sender, do: Application.get_env(:refmd, :mail_sender, {"RefMD", "no-reply@localhost"})

  @doc "An email carrying a one-time login code."
  def login_code(email, code) do
    new()
    |> to(to_string(email))
    |> from(sender())
    |> subject(gettext("Your RefMD login code"))
    |> text_body(
      gettext(
        "Your RefMD login code is %{code}.\n\nIt is valid for 15 minutes. If you did not ask for it, you can ignore this email.\n",
        code: code
      )
    )
  end

  @doc "An email carrying the code that confirms the address of a new user."
  def confirmation(email, code) do
    new()
    |> to(to_string(email))
    |> from(sender())
    |> subject(gettext("Confirm your RefMD email address"))
    |> text_body(
      gettext(
        "Your RefMD confirmation code is %{code}.\n\nEnter it within 15 minutes to finish creating your account. If you did not create an account, you can ignore this email.\n",
        code: code
      )
    )
  end

  @doc "An email inviting someone without an account to a workspace."
  def invitation(email, url) do
    new()
    |> to(to_string(email))
    |> from(sender())
    |> subject(gettext("You are invited to a RefMD workspace"))
    |> text_body(
      gettext(
        "A member of a RefMD workspace invited you to join it.\n\nCreate your account at %{url}. Once you have created it, you are added to the workspace.\n",
        url: url
      )
    )
  end

  @doc "An email notifying a user of a security-relevant account log event."
  def security_notice(email, kinds) do
    lines =
      Enum.map(kinds, fn
        "device_certificate" -> gettext("A device was added to your RefMD account.")
        "device_revocation" -> gettext("A device was removed from your RefMD account.")
        "authority" -> gettext("The identity key of your RefMD account was replaced.")
      end)

    new()
    |> to(to_string(email))
    |> from(sender())
    |> subject(gettext("Security notice for your RefMD account"))
    |> text_body(
      Enum.join(lines, "\n") <>
        "\n\n" <>
        gettext(
          "If you did not do this, sign in from a device you trust, remove the devices you do not recognize, and change how you sign in."
        ) <> "\n"
    )
  end
end
