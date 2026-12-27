defmodule Refmd.Accounts.Methods do
  @moduledoc """
  Login methods configured by the operator (delegated to `Refmd.Accounts.Config`)
  and per-user linked external identity management with lockout protection.
  """

  import Ecto.Query

  alias Refmd.Accounts.{Config, Passkey, User, UserIdentity}
  alias Refmd.Repo

  defdelegate enabled(), to: Config
  defdelegate enabled?(method), to: Config
  defdelegate registration(), to: Config
  defdelegate oidc_provider(), to: Config
  defdelegate enabled_oidc_providers(), to: Config

  @doc "The external OAuth/OIDC strategies linked to `user` (e.g. `[\"github\", \"oidc\"]`)."
  @spec linked_providers(User.t()) :: [String.t()]
  def linked_providers(%User{id: user_id}) do
    from(i in UserIdentity,
      where: i.user_id == ^user_id,
      distinct: true,
      order_by: [asc: i.strategy],
      select: i.strategy
    )
    |> Repo.all()
  end

  @doc """
  Checks whether `user` will still have at least one enabled sign-in method
  after removing `removing` (`:password`, `{:passkey, id}`, or
  `{:identity, strategy}`).
  """
  @spec can_remove_method?(
          User.t(),
          :password | {:passkey, String.t()} | {:identity, String.t()}
        ) :: :ok | {:error, :last_method}
  def can_remove_method?(%User{hashed_password: hashed} = user, removing) do
    enabled_set = MapSet.new(Config.enabled())

    password_count =
      if MapSet.member?(enabled_set, :password) and
           is_binary(hashed) and hashed != "" and
           removing != :password,
         do: 1,
         else: 0

    passkey_count =
      if MapSet.member?(enabled_set, :passkey) do
        total = Repo.aggregate(from(p in Passkey, where: p.user_id == ^user.id), :count)
        if match?({:passkey, _}, removing), do: max(total - 1, 0), else: total
      else
        0
      end

    identity_count =
      linked_providers(user)
      |> Enum.count(fn strategy ->
        atom =
          case strategy do
            "oidc" ->
              if Config.oidc_config() != nil, do: :oidc, else: nil

            "oidc:" <> slug ->
              if Map.has_key?(Config.oidc_providers(), slug), do: :oidc, else: nil

            "github" ->
              :github

            _ ->
              nil
          end

        atom != nil and MapSet.member?(enabled_set, atom) and removing != {:identity, strategy}
      end)

    email_code_count = if MapSet.member?(enabled_set, :email_code), do: 1, else: 0

    if password_count + passkey_count + identity_count + email_code_count > 0 do
      :ok
    else
      {:error, :last_method}
    end
  end

  @doc "Unlinks an OIDC or GitHub external identity from `user`."
  @spec unlink_provider(User.t(), String.t()) ::
          :ok | {:error, :invalid | :not_found | :last_method}
  def unlink_provider(%User{id: user_id} = user, provider) when is_binary(provider) do
    if valid_identity_provider?(provider) do
      with :ok <- can_remove_method?(user, {:identity, provider}) do
        {deleted, _} =
          from(i in UserIdentity, where: i.user_id == ^user_id and i.strategy == ^provider)
          |> Repo.delete_all()

        if deleted > 0, do: :ok, else: {:error, :not_found}
      end
    else
      {:error, :invalid}
    end
  end

  def unlink_provider(_user, _provider), do: {:error, :invalid}

  defp valid_identity_provider?("oidc"), do: true
  defp valid_identity_provider?("github"), do: true

  defp valid_identity_provider?("oidc:" <> slug),
    do: Regex.match?(~r/\A[a-z0-9][a-z0-9_-]{0,31}\z/, slug)

  defp valid_identity_provider?(_), do: false
end
