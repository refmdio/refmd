defmodule Refmd.Push do
  @moduledoc """
  PostgreSQL-backed Web Push subscription store and RFC 8030 / RFC 8292 VAPID
  wakeup alert delivery.

  Because RefMD notifications, workspace invitations, and device enrollment
  requests are end-to-end encrypted, Web Push sends an empty-body (`0`-byte)
  RFC 8030 wakeup POST signed with VAPID (`ES256`, RFC 8292) so third-party
  browser push relays never receive plaintext titles, workspace names, or
  sender metadata. Subscriptions returning HTTP `404` or `410` are pruned
  automatically.
  """

  import Ecto.Query

  alias Refmd.{NetPolicy, Repo}

  @max_per_user 16
  @vapid_exp_seconds 12 * 3_600
  @default_ttl "86400"

  @doc "Returns the configured VAPID public key (base64url) or nil when disabled."
  @spec vapid_public_key() :: String.t() | nil
  def vapid_public_key do
    non_empty_config(:vapid_public_key, ["REFMD_VAPID_PUBLIC_KEY", "VAPID_PUBLIC_KEY"])
  end

  @doc "Returns the configured 32-byte P-256 VAPID private key (base64url) or nil."
  @spec vapid_private_key() :: String.t() | nil
  def vapid_private_key do
    non_empty_config(:vapid_private_key, ["REFMD_VAPID_PRIVATE_KEY", "VAPID_PRIVATE_KEY"])
  end

  @doc "Returns the configured VAPID `sub` contact URI (`mailto:...` or `https://...`)."
  @spec vapid_subject() :: String.t()
  def vapid_subject do
    case non_empty_config(:vapid_subject, ["REFMD_VAPID_SUBJECT", "VAPID_SUBJECT"]) do
      sub when is_binary(sub) ->
        sub

      nil ->
        host = System.get_env("PHX_HOST") || "localhost"
        "mailto:noreply@#{host}"
    end
  end

  @doc "Whether outbound VAPID Web Push delivery is configured."
  @spec delivery_enabled?() :: boolean()
  def delivery_enabled? do
    is_binary(vapid_public_key()) and is_binary(vapid_private_key())
  end

  @doc "Registers or updates a Web Push subscription for `user_id`."
  @spec subscribe(String.t(), map()) :: :ok | {:error, :invalid_subscription}
  def subscribe(user_id, %{
        "endpoint" => endpoint,
        "keys" => %{"p256dh" => p256dh, "auth" => auth}
      })
      when is_binary(user_id) and is_binary(endpoint) and is_binary(p256dh) and is_binary(auth) do
    with {:ok, user_bin} <- Ecto.UUID.dump(user_id),
         :ok <- validate_endpoint(endpoint),
         true <- byte_size(p256dh) in 16..256 and byte_size(auth) in 8..128 do
      now = DateTime.utc_now()

      Repo.insert_all(
        "push_subscriptions",
        [
          %{
            id: Ecto.UUID.bingenerate(),
            user_id: user_bin,
            endpoint: endpoint,
            p256dh: p256dh,
            auth: auth,
            inserted_at: now,
            updated_at: now
          }
        ],
        on_conflict: {:replace, [:p256dh, :auth, :updated_at]},
        conflict_target: [:user_id, :endpoint]
      )

      trim_excess(user_bin)
      :ok
    else
      _ -> {:error, :invalid_subscription}
    end
  end

  def subscribe(_user_id, _params), do: {:error, :invalid_subscription}

  @doc "Removes a Web Push subscription by `endpoint` for `user_id`."
  @spec unsubscribe(String.t(), term()) :: :ok | {:error, :invalid_subscription}
  def unsubscribe(user_id, endpoint) when is_binary(user_id) and is_binary(endpoint) do
    case Ecto.UUID.dump(user_id) do
      {:ok, user_bin} ->
        from(s in "push_subscriptions",
          where: s.user_id == ^user_bin and s.endpoint == ^endpoint
        )
        |> Repo.delete_all()

        :ok

      :error ->
        {:error, :invalid_subscription}
    end
  end

  def unsubscribe(_user_id, _endpoint), do: {:error, :invalid_subscription}

  @doc "Lists active push subscriptions for `user_id`, most recently updated first."
  @spec list(String.t()) :: [
          %{endpoint: String.t(), p256dh: String.t(), auth: String.t(), updated_at: integer()}
        ]
  def list(user_id) when is_binary(user_id) do
    case Ecto.UUID.dump(user_id) do
      {:ok, user_bin} ->
        from(s in "push_subscriptions",
          where: s.user_id == ^user_bin,
          order_by: [desc: s.updated_at],
          select: %{
            endpoint: s.endpoint,
            p256dh: s.p256dh,
            auth: s.auth,
            updated_at: type(s.updated_at, :utc_datetime_usec)
          }
        )
        |> Repo.all()
        |> Enum.map(fn row ->
          Map.update!(row, :updated_at, &DateTime.to_unix(&1, :second))
        end)

      :error ->
        []
    end
  end

  def list(_user_id), do: []

  @doc """
  Triggers a wakeup Web Push for the local user bound to `account_id` (16-byte
  protocol account ID), if VAPID keys and active subscriptions exist.
  """
  @spec notify_account(binary()) :: :ok
  def notify_account(<<_::128>> = account_id) do
    if delivery_enabled?() do
      case Repo.one(
             from(u in "users",
               where: u.account_id == ^account_id and is_nil(u.disabled_at),
               select: u.id
             )
           ) do
        <<_::128>> = user_bin ->
          {:ok, user_id} = Ecto.UUID.load(user_bin)
          notify_user(user_id)

        _ ->
          :ok
      end
    else
      :ok
    end
  end

  def notify_account(_), do: :ok

  @doc """
  Triggers a wakeup Web Push for `user_id` (UUID string) across all registered
  browser subscriptions.
  """
  @spec notify_user(String.t()) :: :ok
  def notify_user(user_id) when is_binary(user_id) do
    with pub_b64 when is_binary(pub_b64) <- vapid_public_key(),
         priv_b64 when is_binary(priv_b64) <- vapid_private_key(),
         subs when subs != [] <- list(user_id) do
      subject = vapid_subject()

      run = fn ->
        Enum.each(subs, &deliver_one(user_id, &1.endpoint, pub_b64, priv_b64, subject))
      end

      if Application.get_env(:refmd, :push_sync, false) do
        run.()
      else
        case Process.whereis(Refmd.Federation.TaskSupervisor) do
          pid when is_pid(pid) ->
            Task.Supervisor.start_child(pid, run)

          _ ->
            run.()
        end
      end

      :ok
    else
      _ -> :ok
    end
  end

  def notify_user(_), do: :ok

  @doc """
  Builds an RFC 8292 `Authorization: vapid t=<jwt>, k=<pub>` header value signed
  with `ES256` (ECDSA P-256 + SHA-256) using `private_key_b64` (32-byte raw
  P-256 scalar, base64url).
  """
  @spec build_vapid_authorization(String.t(), String.t(), String.t(), String.t(), integer()) ::
          {:ok, String.t()} | {:error, atom()}
  def build_vapid_authorization(
        endpoint,
        public_key_b64,
        private_key_b64,
        subject,
        now_sec \\ System.system_time(:second)
      ) do
    with {:ok, aud} <- endpoint_origin(endpoint),
         {:ok, priv_raw} <- decode_b64url(private_key_b64),
         true <- byte_size(priv_raw) == 32 do
      header_b64 =
        %{"typ" => "JWT", "alg" => "ES256"}
        |> JSON.encode!()
        |> Base.url_encode64(padding: false)

      claims_b64 =
        %{"aud" => aud, "exp" => now_sec + @vapid_exp_seconds, "sub" => subject}
        |> JSON.encode!()
        |> Base.url_encode64(padding: false)

      signing_input = header_b64 <> "." <> claims_b64
      der_sig = :crypto.sign(:ecdsa, :sha256, signing_input, [priv_raw, :secp256r1])
      {:"ECDSA-Sig-Value", r, s} = :public_key.der_decode(:"ECDSA-Sig-Value", der_sig)
      raw_sig = <<r::unsigned-big-size(256), s::unsigned-big-size(256)>>
      sig_b64 = Base.url_encode64(raw_sig, padding: false)
      {:ok, "vapid t=#{signing_input}.#{sig_b64}, k=#{public_key_b64}"}
    else
      _ -> {:error, :invalid_vapid_key}
    end
  end

  defp deliver_one(user_id, endpoint, pub_b64, priv_b64, subject) do
    with :ok <- validate_endpoint(endpoint),
         {:ok, auth_header} <- build_vapid_authorization(endpoint, pub_b64, priv_b64, subject) do
      headers = [
        {"authorization", auth_header},
        {"ttl", @default_ttl},
        {"urgency", "normal"},
        {"content-length", "0"}
      ]

      case post_push(endpoint, headers) do
        {:ok, %{status: status}} when status in [404, 410] ->
          _ = unsubscribe(user_id, endpoint)
          :ok

        _ ->
          :ok
      end
    else
      _ -> :ok
    end
  end

  defp post_push(endpoint, headers) do
    case Application.get_env(:refmd, :push_transport) do
      fun when is_function(fun, 2) ->
        fun.(endpoint, headers)

      _ ->
        with {:ok, screened} <- Attesto.OutboundTarget.screen(endpoint, allow_loopback: false) do
          Attesto.PinnedHTTP.request(screened,
            method: :post,
            headers: headers,
            body: "",
            deadline: System.monotonic_time(:millisecond) + 5_000,
            connect_timeout: 3_000,
            body_limit: 16_384,
            max_attempts: 1
          )
        end
    end
  end

  defp endpoint_origin(endpoint) do
    case URI.parse(endpoint) do
      %URI{scheme: "https", host: host, port: port} when is_binary(host) and host != "" ->
        origin =
          if is_integer(port) and port != 443,
            do: "https://#{String.downcase(host)}:#{port}",
            else: "https://#{String.downcase(host)}"

        {:ok, origin}

      _ ->
        {:error, :invalid_endpoint}
    end
  end

  defp decode_b64url(value) when is_binary(value) do
    Base.url_decode64(String.trim(value), padding: false)
  end

  defp trim_excess(user_bin) do
    keep_ids =
      from(s in "push_subscriptions",
        where: s.user_id == ^user_bin,
        order_by: [desc: s.updated_at],
        limit: @max_per_user,
        select: s.id
      )
      |> Repo.all()

    if length(keep_ids) >= @max_per_user do
      from(s in "push_subscriptions",
        where: s.user_id == ^user_bin and s.id not in ^keep_ids
      )
      |> Repo.delete_all()
    end
  end

  defp non_empty_config(app_key, env_vars) do
    raw =
      Application.get_env(:refmd, app_key) ||
        Enum.find_value(env_vars, &System.get_env/1)

    case raw do
      val when is_binary(val) ->
        trimmed = String.trim(val)
        if trimmed == "", do: nil, else: trimmed

      _ ->
        nil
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

      NetPolicy.local_hostname?(host) ->
        {:error, :private_host}

      not NetPolicy.allowed_host_literal?(host) ->
        {:error, :private_host}

      byte_size(endpoint) > 2048 ->
        {:error, :too_long}

      true ->
        :ok
    end
  end
end
