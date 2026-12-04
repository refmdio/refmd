defmodule Refmd.Accounts.SecurityNotice do
  @moduledoc """
  Emails a user when a device is added to or removed from their account, or
  when the account's identity key changes (requirement F-SHARE-5). These are
  server-visible events: the server stores the account log records that
  describe them. An attacker who signs in as the user cannot add a device
  without the user learning of it here as well as on their other devices.
  """

  use Oban.Worker, queue: :maintenance, max_attempts: 5

  use Gettext, backend: RefmdWeb.Gettext

  import Swoosh.Email, except: [new: 0, new: 1]

  @doc "Schedules notices for the kinds of records stored for an account."
  def schedule(account, kinds) do
    kinds =
      kinds
      |> Enum.filter(&(&1 in [:device_certificate, :device_revocation, :authority]))
      |> Enum.uniq()

    if kinds != [] do
      %{
        "account" => Base.url_encode64(account, padding: false),
        "kinds" => Enum.map(kinds, &to_string/1)
      }
      |> new()
      |> Oban.insert()
    end

    :ok
  end

  @impl Oban.Worker
  def perform(%Oban.Job{args: %{"account" => account, "kinds" => kinds}}) do
    with {:ok, account} <- Base.url_decode64(account, padding: false),
         {:ok, user} <- Refmd.Accounts.get_user_by_account(account, authorize?: false) do
      user |> email(kinds) |> Refmd.Mailer.deliver()
    end

    :ok
  end

  defp email(user, kinds) do
    sender = Application.get_env(:refmd, :mail_sender, {"RefMD", "no-reply@localhost"})

    lines =
      Enum.map(kinds, fn
        "device_certificate" -> gettext("A device was added to your RefMD account.")
        "device_revocation" -> gettext("A device was removed from your RefMD account.")
        "authority" -> gettext("The identity key of your RefMD account was replaced.")
      end)

    Swoosh.Email.new()
    |> to(to_string(user.email))
    |> from(sender)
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
