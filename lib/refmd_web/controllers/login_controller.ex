defmodule RefmdWeb.LoginController do
  @moduledoc """
  Server-rendered login and registration pages, used by the web client and by
  the system browser during the OAuth flow of native and command-line clients
  (`docs/sync.md`, section 2).
  """

  use RefmdWeb, :controller

  alias Refmd.Accounts.{LoginCodes, Methods, Password}
  alias RefmdWeb.Session

  # Signing in asks for the email address first, then for a password or a
  # code; creating an account is a page of its own. Neither step tells
  # whether an address has an account.

  def new(conn, params) do
    conn
    |> Session.put_return_to(params["return_to"])
    |> render(:new,
      methods: Methods.enabled(),
      oidc_provider: Methods.oidc_provider(),
      oidc_providers: Methods.enabled_oidc_providers(),
      email: params["email"] || "",
      page_title: gettext("Sign in")
    )
  end

  def continue(conn, %{"email" => email}) when is_binary(email) and email != "" do
    cond do
      Methods.enabled?(:password) ->
        redirect(conn, to: ~p"/login/password?#{%{email: email}}")

      Methods.enabled?(:email_code) ->
        request_code(conn, %{"email" => email})

      true ->
        failed(conn, gettext("Signing in with an email address is not available."))
    end
  end

  def continue(conn, _params), do: redirect(conn, to: ~p"/login")

  def password_form(conn, %{"email" => email}) when is_binary(email) and email != "" do
    if Methods.enabled?(:password) do
      render(conn, :password,
        email: email,
        email_code?: Methods.enabled?(:email_code),
        page_title: gettext("Enter your password")
      )
    else
      redirect(conn, to: ~p"/login")
    end
  end

  def password_form(conn, _params), do: redirect(conn, to: ~p"/login")

  def password(conn, %{"email" => email, "password" => password}) do
    if Methods.enabled?(:password) do
      case Password.sign_in(email, password) do
        {:ok, user} ->
          signed_in(conn, user)

        :error ->
          failed(
            conn,
            gettext("The email address or password is not correct."),
            ~p"/login/password?#{%{email: email}}"
          )
      end
    else
      redirect(conn, to: ~p"/login")
    end
  end

  def request_password_reset(conn, %{"email" => email}) when is_binary(email) and email != "" do
    if Methods.enabled?(:password) do
      Password.request_reset_code(email)

      conn
      |> put_flash(
        :info,
        gettext("If an account exists for that address, a reset code is on its way.")
      )
      |> redirect(to: ~p"/login/password/reset?#{%{email: email}}")
    else
      redirect(conn, to: ~p"/login")
    end
  end

  def request_password_reset(conn, _params), do: redirect(conn, to: ~p"/login")

  def password_reset_form(conn, %{"email" => email}) when is_binary(email) and email != "" do
    if Methods.enabled?(:password) do
      render(conn, :reset_password,
        email: email,
        page_title: gettext("Reset your password")
      )
    else
      redirect(conn, to: ~p"/login")
    end
  end

  def password_reset_form(conn, _params), do: redirect(conn, to: ~p"/login")

  def password_reset(
        conn,
        %{
          "email" => email,
          "code" => code,
          "password" => password,
          "password_confirmation" => confirmation
        }
      ) do
    case Password.reset_with_code(email, code, password, confirmation) do
      {:ok, user} ->
        conn
        |> put_flash(:info, gettext("Your password has been updated."))
        |> signed_in(user)

      {:error, :password_too_short} ->
        failed(
          conn,
          gettext("The password must be at least 12 characters."),
          ~p"/login/password/reset?#{%{email: email}}"
        )

      {:error, :password_mismatch} ->
        failed(
          conn,
          gettext("The password confirmation does not match."),
          ~p"/login/password/reset?#{%{email: email}}"
        )

      {:error, _} ->
        failed(
          conn,
          gettext("The code is not correct or has expired."),
          ~p"/login/password/reset?#{%{email: email}}"
        )
    end
  end

  def password_reset(conn, _params), do: redirect(conn, to: ~p"/login")

  def register_form(conn, params) do
    methods = Methods.enabled()

    if :password in methods or :email_code in methods do
      render(conn, :register,
        email: params["email"] || "",
        password?: :password in methods,
        registration: Methods.registration(),
        page_title: gettext("Create account")
      )
    else
      failed(conn, gettext("Creating an account is not available on this server."))
    end
  end

  def register(conn, %{"email" => email, "password" => password} = params) do
    case Password.register(email, password, params["password_confirmation"] || "") do
      {:ok, _user} ->
        conn
        |> put_flash(:info, gettext("Enter the code we sent to confirm your email address."))
        |> redirect(to: ~p"/login/code?#{%{email: email}}")

      {:error, :forbidden} ->
        failed(conn, gettext("Registration with a password is not available."), ~p"/register")

      {:error, %Ecto.Changeset{} = changeset} ->
        if email_already_taken_only?(changeset) do
          # Avoid revealing whether a confirmed account already exists for
          # this address: redirect identically to a fresh registration.
          conn
          |> put_flash(:info, gettext("Enter the code we sent to confirm your email address."))
          |> redirect(to: ~p"/login/code?#{%{email: email}}")
        else
          failed(conn, registration_error(changeset), ~p"/register?#{%{email: email}}")
        end

      {:error, error} ->
        failed(conn, registration_error(error), ~p"/register?#{%{email: email}}")
    end
  end

  def request_code(conn, %{"email" => email}) do
    LoginCodes.deliver(email)

    conn
    |> put_flash(:info, gettext("If the address can sign in, a code is on its way."))
    |> redirect(to: ~p"/login/code?#{%{email: email}}")
  end

  def code_form(conn, %{"email" => email}) when is_binary(email) and email != "" do
    render(conn, :code, email: email, page_title: gettext("Enter your sign-in code"))
  end

  def code_form(conn, _params), do: redirect(conn, to: ~p"/login")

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

  def sign_out(conn, params) do
    target =
      case params["return_to"] do
        path when is_binary(path) ->
          if Session.local_path?(path),
            do: "/login?" <> URI.encode_query(%{return_to: path}),
            else: ~p"/login"

        _ ->
          ~p"/login"
      end

    conn |> Session.sign_out() |> redirect(to: target)
  end

  defp signed_in(conn, user) do
    conn = Session.sign_in(conn, user)
    {path, conn} = Session.pop_return_to(conn)
    redirect(conn, to: path)
  end

  defp failed(conn, message, path \\ ~p"/login") do
    conn |> put_flash(:error, message) |> redirect(to: path)
  end

  defp email_already_taken_only?(%Ecto.Changeset{errors: [{:email, {_msg, opts}}]}) do
    Keyword.get(opts, :constraint) == :unique
  end

  defp email_already_taken_only?(_), do: false

  # Messages for people, never echoing what they typed.
  defp registration_error(%Ecto.Changeset{errors: errors}) do
    errors
    |> Enum.map(&describe/1)
    |> Enum.uniq()
    |> Enum.join(" ")
    |> case do
      "" -> gettext("Registration failed.")
      message -> message
    end
  end

  defp registration_error(_error), do: gettext("Registration failed.")

  defp describe({:password, _}),
    do: gettext("The password needs at least 12 characters.")

  defp describe({:password_confirmation, _}),
    do: gettext("The two passwords do not match.")

  defp describe({:email, {message, _}}) when is_binary(message) do
    if message =~ "invitation",
      do: gettext("Registration on this server needs an invitation."),
      else: gettext("This email address cannot be registered.")
  end

  defp describe(_error), do: gettext("Registration failed.")
end
