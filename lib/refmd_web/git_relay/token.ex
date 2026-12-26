defmodule RefmdWeb.GitRelay.Token do
  @moduledoc """
  Short-lived, single-use signed tokens authorizing one zero-knowledge Git
  relay tunnel to a validated `{host, port, proto}` target.
  """

  alias Refmd.GitRelay.Policy
  alias RefmdWeb.GitRelay.Limits

  @salt "git_relay"
  @max_age 60

  @type claims :: %{
          user_id: String.t(),
          host: String.t(),
          port: pos_integer(),
          proto: Policy.proto(),
          jti: String.t()
        }

  @spec max_age() :: pos_integer()
  def max_age, do: @max_age

  @spec issue(String.t(), Policy.target()) :: String.t()
  def issue(user_id, %{host: host, port: port, proto: proto}) when is_binary(user_id) do
    jti = :crypto.strong_rand_bytes(16) |> Base.url_encode64(padding: false)

    payload = %{
      "u" => user_id,
      "h" => host,
      "p" => port,
      "r" => Atom.to_string(proto),
      "j" => jti
    }

    Phoenix.Token.sign(RefmdWeb.Endpoint, @salt, payload)
  end

  @spec verify_and_consume(String.t()) :: {:ok, claims()} | {:error, atom()}
  def verify_and_consume(token) when is_binary(token) do
    with {:ok, %{"u" => user_id, "h" => host, "p" => port, "r" => proto, "j" => jti}} <-
           Phoenix.Token.verify(RefmdWeb.Endpoint, @salt, token, max_age: @max_age),
         {:ok, _user} <- Refmd.Accounts.get_active_user(user_id),
         {:ok, target} <- Policy.validate_target(host, port, proto),
         :ok <- Limits.consume_jti(jti) do
      {:ok,
       %{
         user_id: user_id,
         host: target.host,
         port: target.port,
         proto: target.proto,
         jti: jti
       }}
    else
      {:error, reason} when is_atom(reason) -> {:error, reason}
      _ -> {:error, :invalid_token}
    end
  end

  def verify_and_consume(_), do: {:error, :invalid_token}
end
