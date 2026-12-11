defmodule Refmd.Accounts.Passkeys do
  @moduledoc """
  Passkey registration and sign-in (WebAuthn), verified with Wax. Passkeys
  are discoverable credentials that require user verification, so a user signs
  in without typing an email address.
  """

  require Ash.Query

  alias Refmd.Accounts.{Passkey, User}
  alias Refmd.Repo
  import Ecto.Query, only: [from: 2]

  @algorithms [-7, -8, -257]

  @doc "Returns the number of registered passkeys for `user`."
  def count_for_user(%User{id: user_id}) do
    from(p in "passkeys",
      where: p.user_id == type(^user_id, Ecto.UUID),
      select: count(p.id)
    )
    |> Repo.one()
  end

  @doc "A registration challenge and the options for `navigator.credentials.create`."
  def registration_options(%User{} = user, origin) do
    challenge =
      Wax.new_registration_challenge(
        origin: origin,
        rp_id: :auto,
        attestation: "none",
        user_verification: "required",
        trusted_attestation_types: [:none, :self, :basic, :uncertain, :attca]
      )

    exclude =
      user
      |> passkeys()
      |> Enum.map(&%{type: "public-key", id: encode(&1.credential_id)})

    options = %{
      challenge: encode(challenge.bytes),
      rp: %{id: challenge.rp_id, name: "RefMD"},
      user: %{
        id: encode(Ecto.UUID.dump!(user.id)),
        name: to_string(user.email),
        displayName: to_string(user.email)
      },
      pubKeyCredParams: Enum.map(@algorithms, &%{type: "public-key", alg: &1}),
      authenticatorSelection: %{residentKey: "required", userVerification: "required"},
      attestation: "none",
      excludeCredentials: exclude
    }

    {challenge, options}
  end

  @doc "Verifies a registration response and stores the passkey."
  def register(%User{} = user, challenge, %{
        "attestationObject" => attestation,
        "clientDataJSON" => client_data
      }) do
    with {:ok, attestation} <- decode(attestation),
         {:ok, client_data} <- decode(client_data),
         {:ok, {auth_data, _attestation}} <- Wax.register(attestation, client_data, challenge) do
      credential = auth_data.attested_credential_data

      Passkey
      |> Ash.Changeset.for_create(:create, %{
        user_id: user.id,
        credential_id: credential.credential_id,
        public_key: CBOR.encode(credential.credential_public_key),
        sign_count: auth_data.sign_count
      })
      |> Ash.create()
    else
      _ -> {:error, :invalid}
    end
  end

  def register(_user, _challenge, _response), do: {:error, :invalid}

  @doc "An authentication challenge and the options for `navigator.credentials.get`."
  def authentication_options(origin) do
    challenge =
      Wax.new_authentication_challenge(
        origin: origin,
        rp_id: :auto,
        user_verification: "required"
      )

    {challenge,
     %{challenge: encode(challenge.bytes), rpId: challenge.rp_id, userVerification: "required"}}
  end

  @doc "Verifies an authentication response and returns the passkey's user."
  def authenticate(challenge, %{"id" => id, "response" => response}) do
    with {:ok, credential_id} <- decode(id),
         {:ok, passkey} <- find(credential_id),
         {:ok, cose_key, _} <- CBOR.decode(passkey.public_key),
         {:ok, auth_data} <- decode(response["authenticatorData"]),
         {:ok, signature} <- decode(response["signature"]),
         {:ok, client_data} <- decode(response["clientDataJSON"]),
         {:ok, verified} <-
           Wax.authenticate(credential_id, auth_data, signature, client_data, challenge, [
             {credential_id, cose_key}
           ]),
         :ok <- check_counter(passkey, verified.sign_count),
         {:ok, _} <-
           passkey
           |> Ash.Changeset.for_update(:record_use, %{sign_count: verified.sign_count})
           |> Ash.update(),
         {:ok, user} <- Refmd.Accounts.get_user(passkey.user_id) do
      {:ok, user}
    else
      _ -> :error
    end
  end

  def authenticate(_challenge, _response), do: :error

  # A counter that does not increase indicates a cloned authenticator, unless
  # the authenticator does not count at all.
  defp check_counter(%{sign_count: 0}, 0), do: :ok
  defp check_counter(%{sign_count: stored}, presented) when presented > stored, do: :ok
  defp check_counter(_passkey, _presented), do: :error

  defp find(credential_id) do
    Passkey
    |> Ash.Query.filter(credential_id == ^credential_id)
    |> Ash.read_one()
    |> case do
      {:ok, %Passkey{} = passkey} -> {:ok, passkey}
      _ -> :error
    end
  end

  defp passkeys(user) do
    Passkey |> Ash.Query.filter(user_id == ^user.id) |> Ash.read!()
  end

  defp encode(bytes), do: Base.url_encode64(bytes, padding: false)

  defp decode(value) when is_binary(value), do: Base.url_decode64(value, padding: false)
  defp decode(_value), do: :error
end
