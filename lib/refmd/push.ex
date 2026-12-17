defmodule Refmd.Push do
  @moduledoc """
  Web Push subscription store and VAPID configuration for browser wakeup alerts.

  Subscriptions are kept per authenticated user in ETS (bounded per user) and
  validated to accept only HTTPS endpoints outside private/loopback ranges.
  """

  use GenServer

  @table :refmd_push_subscriptions
  @max_per_user 16

  def start_link(_opts) do
    GenServer.start_link(__MODULE__, :ok, name: __MODULE__)
  end

  @doc "Returns the configured VAPID public key (base64url) or nil when disabled."
  def vapid_public_key do
    raw =
      Application.get_env(:refmd, :vapid_public_key) ||
        System.get_env("REFMD_VAPID_PUBLIC_KEY") ||
        System.get_env("VAPID_PUBLIC_KEY")

    case raw do
      key when is_binary(key) ->
        trimmed = String.trim(key)
        if trimmed == "", do: nil, else: trimmed

      _ ->
        nil
    end
  end

  @doc "Registers or updates a Web Push subscription for `user_id`."
  def subscribe(user_id, %{
        "endpoint" => endpoint,
        "keys" => %{"p256dh" => p256dh, "auth" => auth}
      })
      when is_binary(endpoint) and is_binary(p256dh) and is_binary(auth) do
    with :ok <- validate_endpoint(endpoint),
         true <- byte_size(p256dh) in 16..256 and byte_size(auth) in 8..128 do
      GenServer.call(__MODULE__, {:subscribe, user_id, endpoint, p256dh, auth})
    else
      _ -> {:error, :invalid_subscription}
    end
  end

  def subscribe(_user_id, _params), do: {:error, :invalid_subscription}

  @doc "Removes a Web Push subscription by `endpoint` for `user_id`."
  def unsubscribe(user_id, endpoint) when is_binary(endpoint) do
    GenServer.call(__MODULE__, {:unsubscribe, user_id, endpoint})
  end

  def unsubscribe(_user_id, _endpoint), do: {:error, :invalid_subscription}

  @doc "Lists active push subscriptions for `user_id`."
  def list(user_id) do
    case :ets.lookup(@table, user_id) do
      [{^user_id, subs}] -> subs
      [] -> []
    end
  end

  defp validate_endpoint(endpoint) do
    uri = URI.parse(endpoint)
    host = if is_binary(uri.host), do: String.downcase(String.trim(uri.host)), else: ""

    cond do
      uri.scheme != "https" ->
        {:error, :https_required}

      host == "" or uri.userinfo != nil ->
        {:error, :missing_host}

      host in ["localhost", "localhost."] or
        String.ends_with?(host, ".localhost") or
        String.ends_with?(host, ".local") or
          String.ends_with?(host, ".internal") ->
        {:error, :private_host}

      not allowed_host_ip?(host) ->
        {:error, :private_host}

      byte_size(endpoint) > 2048 ->
        {:error, :too_long}

      true ->
        :ok
    end
  end

  defp allowed_host_ip?(host) do
    bare = host |> String.trim_leading("[") |> String.trim_trailing("]")

    case :inet.parse_address(String.to_charlist(bare)) do
      {:ok, ip} -> RefmdWeb.GitRelay.Policy.public_ip?(ip)
      {:error, _} -> true
    end
  end

  @impl true
  def init(:ok) do
    :ets.new(@table, [:named_table, :set, :protected, read_concurrency: true])
    {:ok, %{}}
  end

  @impl true
  def handle_call({:subscribe, user_id, endpoint, p256dh, auth}, _from, state) do
    existing = list(user_id) |> Enum.reject(&(&1.endpoint == endpoint))

    entry = %{
      endpoint: endpoint,
      p256dh: p256dh,
      auth: auth,
      updated_at: System.system_time(:second)
    }

    updated = [entry | existing] |> Enum.take(@max_per_user)
    :ets.insert(@table, {user_id, updated})
    {:reply, :ok, state}
  end

  @impl true
  def handle_call({:unsubscribe, user_id, endpoint}, _from, state) do
    updated = list(user_id) |> Enum.reject(&(&1.endpoint == endpoint))

    if updated == [] do
      :ets.delete(@table, user_id)
    else
      :ets.insert(@table, {user_id, updated})
    end

    {:reply, :ok, state}
  end
end
