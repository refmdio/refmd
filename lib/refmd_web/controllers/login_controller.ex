defmodule RefmdWeb.LoginController do
  @moduledoc """
  Server-rendered login and registration pages, used by the web client and by
  the system browser during the OAuth flow of native and command-line clients
  (`docs/sync.md`, section 2).
  """

  use RefmdWeb, :controller

  alias Refmd.Accounts.{LoginCodes, Methods, User}
  alias RefmdWeb.Session

  def new(conn, params) do
    conn
    |> Session.put_return_to(params["return_to"])
    |> render(:new,
      methods: Methods.enabled(),
      registration: Methods.registration(),
      page_title: gettext("Sign in")
    )
  end

  def password(conn, %{"email" => email, "password" => password}) do
    with true <- Methods.enabled?(:password),
         {:ok, user} <- sign_in_with_password(email, password) do
      signed_in(conn, user)
    else
      _ -> failed(conn, gettext("The email address or password is not correct."))
    end
  end

  def register(conn, %{"email" => email, "password" => password} = params) do
    changeset =
      Ash.Changeset.for_create(User, :register_with_password, %{
        email: email,
        password: password,
        password_confirmation: params["password_confirmation"] || ""
      })

    with true <- Methods.enabled?(:password),
         :ok <- discard_unconfirmed(email),
         {:ok, _user} <- Ash.create(changeset),
         {:ok, code} <- LoginCodes.issue(email, :confirm) do
      email |> Refmd.Accounts.Email.confirmation(code) |> Refmd.Mailer.deliver()

      conn
      |> put_flash(:info, gettext("Enter the code we sent to confirm your email address."))
      |> redirect(to: ~p"/login/code?#{%{email: email}}")
    else
      {:error, error} -> failed(conn, registration_error(error))
      _ -> failed(conn, gettext("Registration with a password is not available."))
    end
  end

  def request_code(conn, %{"email" => email}) do
    LoginCodes.deliver(email)

    conn
    |> put_flash(:info, gettext("If the address can sign in, a code is on its way."))
    |> redirect(to: ~p"/login/code?#{%{email: email}}")
  end

  def code_form(conn, params) do
    render(conn, :code,
      email: params["email"] || "",
      page_title: gettext("Enter your login code")
    )
  end

  def code(conn, %{"email" => email, "code" => code}) do
    case LoginCodes.verify(email, code) do
      {:ok, user} ->
        signed_in(conn, user)

      :error ->
        failed(
          conn,
          gettext("The code is not correct or has expired."),
          ~p"/login/code?#{%{email: email}}"
        )
    end
  end

  def sign_out(conn, _params) do
    conn |> Session.sign_out() |> redirect(to: ~p"/login")
  end

  # A registration whose address was never confirmed may be replaced: nobody
  # has proven that they own the address.
  defp discard_unconfirmed(email) do
    case Refmd.Accounts.get_user_by_email(email, authorize?: false) do
      {:ok, %User{confirmed_at: nil} = user} ->
        Ash.destroy!(user, authorize?: false)
        :ok

      _ ->
        :ok
    end
  end

  defp sign_in_with_password(email, password) do
    User
    |> Ash.Query.for_read(:sign_in_with_password, %{email: email, password: password})
    |> Ash.read_one()
    |> case do
      {:ok, %User{} = user} -> {:ok, user}
      _ -> :error
    end
  end

  defp signed_in(conn, user) do
    conn = Session.sign_in(conn, user)
    {path, conn} = Session.pop_return_to(conn)
    redirect(conn, to: path)
  end

  defp failed(conn, message, path \\ ~p"/login") do
    conn |> put_flash(:error, message) |> redirect(to: path)
  end

  # Messages for people, never echoing what they typed.
  defp registration_error(error) do
    error
    |> Ash.Error.to_error_class()
    |> Map.get(:errors, [])
    |> Enum.map(&describe/1)
    |> Enum.uniq()
    |> Enum.join(" ")
    |> case do
      "" -> gettext("Registration failed.")
      message -> message
    end
  end

  defp describe(%{field: :password}),
    do: gettext("The password needs at least 12 characters.")

  defp describe(%{field: :password_confirmation}),
    do: gettext("The two passwords do not match.")

  defp describe(%{field: :email, message: message}) when is_binary(message) do
    if message =~ "invitation",
      do: gettext("Registration on this server needs an invitation."),
      else: gettext("This email address cannot be registered.")
  end

  defp describe(_error), do: gettext("Registration failed.")
end
