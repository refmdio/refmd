defmodule Refmd.Accounts do
  @moduledoc """
  Server accounts and login (`docs/sync.md`, sections 2 and 11).

  A user signs in with one of the login methods the operator enables, and is
  bound to the identifier of the protocol account that the user's first client
  creates. Login grants access to the service only; it never grants the
  ability to decrypt protected content.
  """

  import Ecto.Changeset
  import Ecto.Query

  alias Refmd.Accounts.{Invitation, User}
  alias Refmd.Repo

  @min_password_length 12

  @doc "Lists all users, oldest first."
  @spec list_users() :: [User.t()]
  def list_users do
    from(u in User, order_by: [asc: u.inserted_at]) |> Repo.all()
  end

  @doc "Gets a user by UUID."
  @spec get_user(Ecto.UUID.t()) :: {:ok, User.t()} | {:error, :not_found}
  def get_user(id) when is_binary(id) do
    with {:ok, uuid} <- Ecto.UUID.cast(id),
         %User{} = user <- Repo.get(User, uuid) do
      {:ok, user}
    else
      _ -> {:error, :not_found}
    end
  end

  def get_user(_), do: {:error, :not_found}

  @doc "Gets an enabled (non-disabled) user by UUID."
  @spec get_active_user(Ecto.UUID.t()) :: {:ok, User.t()} | {:error, :not_found}
  def get_active_user(id) when is_binary(id) do
    with {:ok, uuid} <- Ecto.UUID.cast(id),
         %User{} = user <-
           Repo.one(from(u in User, where: u.id == ^uuid and is_nil(u.disabled_at))) do
      {:ok, user}
    else
      _ -> {:error, :not_found}
    end
  end

  def get_active_user(_), do: {:error, :not_found}

  @doc "Gets a user by email address (case-insensitive)."
  @spec get_user_by_email(String.t()) :: {:ok, User.t()} | {:error, :not_found}
  def get_user_by_email(email) when is_binary(email) do
    case Repo.one(from(u in User, where: fragment("? = ?::citext", u.email, ^email))) do
      %User{} = user -> {:ok, user}
      nil -> {:error, :not_found}
    end
  end

  def get_user_by_email(_), do: {:error, :not_found}

  @doc "Gets a user by bound protocol account identifier."
  @spec get_user_by_account(binary()) :: {:ok, User.t()} | {:error, :not_found}
  def get_user_by_account(account_id) when is_binary(account_id) do
    case Repo.one(from(u in User, where: u.account_id == ^account_id)) do
      %User{} = user -> {:ok, user}
      nil -> {:error, :not_found}
    end
  end

  def get_user_by_account(_), do: {:error, :not_found}

  @doc "Checks whether a new account may be registered for `email`."
  @spec registration_allowed?(String.t(), keyword()) :: boolean()
  def registration_allowed?(email, opts \\ []) when is_binary(email) do
    Keyword.get(opts, :operator, false) or
      Application.get_env(:refmd, __MODULE__, [])[:registration] != :invite_only or
      email_exists?(email) or
      pending_invitation?(email)
  end

  @doc """
  Registers an unconfirmed user with an email address and password.
  """
  @spec register_with_password(String.t(), String.t(), String.t(), keyword()) ::
          {:ok, User.t()} | {:error, Ecto.Changeset.t()}
  def register_with_password(email, password, password_confirmation, opts \\ []) do
    changeset =
      %User{}
      |> cast(%{email: email}, [:email])
      |> validate_required([:email])
      |> validate_registration(email, opts)
      |> validate_new_password(password, password_confirmation)
      |> unique_constraint(:email, name: :users_unique_email_index)

    if changeset.valid? do
      changeset
      |> put_change(:hashed_password, Argon2.hash_pwd_salt(password))
      |> Repo.insert()
    else
      {:error, changeset}
    end
  end

  @doc """
  Registers or retrieves a confirmed user without a password (for email codes,
  passkeys, or operator creation).
  """
  @spec register_without_password(String.t(), keyword()) ::
          {:ok, User.t()} | {:error, Ecto.Changeset.t()}
  def register_without_password(email, opts \\ []) when is_binary(email) do
    case get_user_by_email(email) do
      {:ok, %User{} = existing} ->
        {:ok, existing}

      {:error, :not_found} ->
        changeset =
          %User{}
          |> cast(%{email: email}, [:email])
          |> validate_required([:email])
          |> validate_registration(email, opts)
          |> put_change(:confirmed_at, DateTime.utc_now())
          |> unique_constraint(:email, name: :users_unique_email_index)

        case Repo.insert(changeset) do
          {:ok, user} ->
            {:ok, user}

          {:error, %Ecto.Changeset{} = cs} ->
            # Handle a concurrent upsert race gracefully.
            case get_user_by_email(email) do
              {:ok, %User{} = existing} -> {:ok, existing}
              _ -> {:error, cs}
            end
        end
    end
  end

  @doc """
  Confirms `user`'s email address. Without `keep_password: true`, discards any
  unproven password set before confirmation.
  """
  @spec confirm_user(User.t(), boolean()) :: {:ok, User.t()} | {:error, Ecto.Changeset.t()}
  def confirm_user(user, keep_password \\ false)

  def confirm_user(%User{confirmed_at: %DateTime{}} = user, _keep_password), do: {:ok, user}

  def confirm_user(%User{} = user, keep_password) do
    changes =
      if keep_password,
        do: %{confirmed_at: DateTime.utc_now()},
        else: %{confirmed_at: DateTime.utc_now(), hashed_password: nil}

    user |> change(changes) |> Repo.update()
  end

  @doc "Disables `user` so it can no longer sign in or use its tokens."
  @spec disable_user(User.t()) :: {:ok, User.t()} | {:error, Ecto.Changeset.t()}
  def disable_user(%User{} = user) do
    user |> change(disabled_at: DateTime.utc_now()) |> Repo.update()
  end

  @doc "Re-enables a disabled `user`."
  @spec enable_user(User.t()) :: {:ok, User.t()} | {:error, Ecto.Changeset.t()}
  def enable_user(%User{} = user) do
    user |> change() |> force_change(:disabled_at, nil) |> Repo.update()
  end

  @doc "Records `signed_out_at` on `user` so earlier tokens are rejected."
  @spec sign_out_everywhere(User.t()) :: {:ok, User.t()} | {:error, Ecto.Changeset.t()}
  def sign_out_everywhere(%User{} = user) do
    user |> change(signed_out_at: DateTime.utc_now()) |> Repo.update()
  end

  @doc "Binds `user` to a protocol account identifier."
  @spec bind_account(User.t(), binary()) :: {:ok, User.t()} | {:error, Ecto.Changeset.t()}
  def bind_account(%User{} = user, account_id) do
    user |> User.account_changeset(account_id) |> Repo.update()
  end

  @doc "Sets or replaces `user`'s password hash."
  @spec set_password(User.t(), String.t(), String.t()) ::
          {:ok, User.t()} | {:error, Ecto.Changeset.t()}
  def set_password(%User{} = user, password, password_confirmation) do
    changeset =
      user
      |> change()
      |> validate_new_password(password, password_confirmation)

    if changeset.valid? do
      changeset
      |> put_change(:hashed_password, Argon2.hash_pwd_salt(password))
      |> Repo.update()
    else
      {:error, changeset}
    end
  end

  @doc "Clears `user`'s password hash."
  @spec clear_password(User.t()) :: {:ok, User.t()} | {:error, Ecto.Changeset.t()}
  def clear_password(%User{} = user) do
    user |> change() |> force_change(:hashed_password, nil) |> Repo.update()
  end

  @doc "Updates `user`'s confirmed email address."
  @spec change_email(User.t(), String.t()) :: {:ok, User.t()} | {:error, Ecto.Changeset.t()}
  def change_email(%User{} = user, email) do
    user
    |> User.email_changeset(%{email: email, confirmed_at: DateTime.utc_now()})
    |> Repo.update()
  end

  @doc "Deletes a user row."
  @spec delete_user!(User.t()) :: User.t()
  def delete_user!(%User{} = user), do: Repo.delete!(user)

  @doc "Deletes unconfirmed user registrations older than `cutoff`."
  @spec purge_unconfirmed_users(DateTime.t()) :: {non_neg_integer(), nil | [term()]}
  def purge_unconfirmed_users(%DateTime{} = cutoff) do
    from(u in User, where: is_nil(u.confirmed_at) and u.inserted_at < ^cutoff)
    |> Repo.delete_all()
  end

  @doc "Whether `account_id` belongs to a local user on this server."
  @spec local_account?(binary()) :: boolean()
  def local_account?(<<_::128>> = account_id) do
    from(u in User, where: u.account_id == ^account_id) |> Repo.exists?()
  end

  def local_account?(_), do: false

  @doc "Returns the `MapSet` of 16-byte `account_ids` belonging to local users."
  @spec local_account_ids([binary()]) :: MapSet.t(binary())
  def local_account_ids([]), do: MapSet.new()

  def local_account_ids(account_ids) when is_list(account_ids) do
    valid =
      account_ids
      |> Enum.filter(&(is_binary(&1) and byte_size(&1) == 16))
      |> Enum.uniq()

    if valid == [] do
      MapSet.new()
    else
      from(u in User, where: u.account_id in ^valid, select: u.account_id)
      |> Repo.all()
      |> MapSet.new()
    end
  end

  @doc "Whether `email` has an invitation that no account has accepted yet."
  @spec pending_invitation?(String.t()) :: boolean()
  def pending_invitation?(email) when is_binary(email) do
    from(i in Invitation,
      where: fragment("? = ?::citext", i.email, ^email) and is_nil(i.accepted_account)
    )
    |> Repo.exists?()
  end

  def pending_invitation?(_), do: false

  defp email_exists?(email) do
    from(u in User, where: fragment("? = ?::citext", u.email, ^email))
    |> Repo.exists?()
  end

  defp validate_registration(changeset, email, opts) do
    if is_binary(email) and not registration_allowed?(email, opts) do
      add_error(changeset, :email, "registration requires an invitation")
    else
      changeset
    end
  end

  defp validate_new_password(changeset, password, password_confirmation) do
    cond do
      not is_binary(password) or String.length(password) < @min_password_length ->
        add_error(changeset, :password, "must be at least #{@min_password_length} characters")

      password != password_confirmation ->
        add_error(changeset, :password_confirmation, "does not match password")

      true ->
        changeset
    end
  end
end
