defmodule RefmdWeb.FederationController do
  @moduledoc """
  Authenticated Server-to-Server (S2S) federation endpoints under
  `/_refmd/federation/v1/*`, guarded by `RefmdWeb.Plugs.S2sAuth`.
  """

  use RefmdWeb, :controller

  alias Refmd.Federation.{Accounts, Config, Invites, Presence, Sync}
  alias Refmd.Protocol
  alias Refmd.Sync.{Attachments, Objects}

  @doc "GET /_refmd/federation/v1/accounts/resolve?handle=@localpart:server"
  def resolve_account(conn, %{"handle" => raw_handle}) when is_binary(raw_handle) do
    with {:ok, localpart, server_name} <- Protocol.validate_federated_handle(raw_handle),
         true <- server_name == Config.server_name(),
         {:ok, %{account_id: <<_::128>> = account}} <-
           Accounts.get_local_user_by_handle(localpart) do
      json(conn, %{
        account: Base.url_encode64(account, padding: false),
        handle: "@#{localpart}:#{server_name}",
        home_server: server_name,
        records: Accounts.export_account_records_b64(account)
      })
    else
      _ ->
        conn |> put_status(404) |> json(%{error: "not_found"})
    end
  end

  def resolve_account(conn, _params) do
    conn |> put_status(400) |> json(%{error: "bad_request"})
  end

  @doc "GET /_refmd/federation/v1/accounts/:account/records?from=0"
  def account_records(conn, %{"account" => encoded} = params) do
    origin = conn.assigns.s2s_origin
    from_seq = parse_non_neg_int(Map.get(params, "from"), 0)

    with {:ok, <<_::128>> = account} <- Base.url_decode64(encoded, padding: false),
         true <- Objects.exists?(:account, account),
         true <- account_records_visible_to_peer?(account, origin) do
      json(conn, %{
        account: encoded,
        records: Accounts.export_account_records_b64(account, from_seq)
      })
    else
      _ ->
        conn |> put_status(404) |> json(%{error: "not_found"})
    end
  end

  defp account_records_visible_to_peer?(account, origin) do
    if Accounts.local_account?(account) do
      true
    else
      # Non-local cached account logs are only exposed to peers that share a workspace with them.
      import Ecto.Query

      workspaces =
        from(p in "workspace_federation_peers",
          where: p.server_name == ^origin,
          select: p.workspace
        )
        |> Refmd.Repo.all()

      Enum.any?(workspaces, &Objects.workspace_principal?(&1, account))
    end
  end

  @doc "POST /_refmd/federation/v1/invites/:workspace (Stage 1 consent-first invite)"
  def receive_invite(conn, %{"workspace" => encoded} = params) do
    origin = conn.assigns.s2s_origin

    with {:ok, <<_::128>> = workspace} <- Base.url_decode64(encoded, padding: false),
         {:ok, verified} <- Invites.receive_invite(origin, workspace, params) do
      json(conn, %{
        ok: true,
        invite_hash: Base.encode64(verified.invite_hash)
      })
    else
      {:error, :not_found} ->
        conn |> put_status(404) |> json(%{error: "not_found"})

      {:error, :rate_limited} ->
        conn |> put_status(429) |> json(%{error: "rate_limited"})

      _ ->
        conn |> put_status(400) |> json(%{error: "invalid"})
    end
  end

  @doc "POST /_refmd/federation/v1/workspaces/:workspace/join (Stage 2 accept)"
  def join_workspace(conn, %{"workspace" => encoded} = params) do
    origin = conn.assigns.s2s_origin

    with {:ok, <<_::128>> = workspace} <- Base.url_decode64(encoded, padding: false),
         {:ok, state_payload} <- Sync.handle_join(origin, workspace, params) do
      json(conn, state_payload)
    else
      {:error, :forbidden} ->
        conn |> put_status(403) |> json(%{error: "forbidden"})

      {:error, :not_found} ->
        conn |> put_status(404) |> json(%{error: "not_found"})

      _ ->
        conn |> put_status(400) |> json(%{error: "invalid"})
    end
  end

  @doc "PUT /_refmd/federation/v1/transactions/:txn_id (full-mesh replication)"
  def receive_transaction(conn, %{"txn_id" => txn_id} = params) do
    origin = conn.assigns.s2s_origin

    case Sync.receive_transaction(origin, txn_id, params) do
      {:ok, stats} ->
        json(conn, stats)

      {:error, :forbidden} ->
        conn |> put_status(403) |> json(%{error: "forbidden"})

      {:error, _reason} ->
        conn |> put_status(400) |> json(%{error: "invalid"})
    end
  end

  @doc "POST /_refmd/federation/v1/workspaces/:workspace/missing (bounded causal backfill)"
  def missing_entries(conn, %{"workspace" => encoded} = params) do
    origin = conn.assigns.s2s_origin
    limit = parse_non_neg_int(Map.get(params, "limit"), 100)
    raw_heads = Map.get(params, "known_heads", [])

    with {:ok, <<_::128>> = workspace} <- Base.url_decode64(encoded, padding: false),
         true <- Sync.authorized_peer?(workspace, origin),
         {:ok, known_heads} <- decode_hashes(raw_heads),
         {:ok, payload} <- Sync.export_missing(workspace, known_heads, limit) do
      json(conn, payload)
    else
      false ->
        conn |> put_status(403) |> json(%{error: "forbidden"})

      {:error, :not_found} ->
        conn |> put_status(404) |> json(%{error: "not_found"})

      _ ->
        conn |> put_status(400) |> json(%{error: "invalid"})
    end
  end

  @doc "GET /_refmd/federation/v1/workspaces/:workspace/state"
  def workspace_state(conn, %{"workspace" => encoded}) do
    origin = conn.assigns.s2s_origin

    with {:ok, <<_::128>> = workspace} <- Base.url_decode64(encoded, padding: false),
         true <- Sync.authorized_peer?(workspace, origin),
         {:ok, payload} <- Sync.export_state(workspace) do
      json(conn, payload)
    else
      false ->
        conn |> put_status(403) |> json(%{error: "forbidden"})

      {:error, :not_found} ->
        conn |> put_status(404) |> json(%{error: "not_found"})

      _ ->
        conn |> put_status(400) |> json(%{error: "invalid"})
    end
  end

  @doc "PUT /_refmd/federation/v1/presence (ephemeral cross-server presence EDU)"
  def receive_presence(conn, params) do
    origin = conn.assigns.s2s_origin

    case Presence.receive_presence(origin, params) do
      :ok ->
        json(conn, %{ok: true})

      {:error, :forbidden} ->
        conn |> put_status(403) |> json(%{error: "forbidden"})

      {:error, :too_large} ->
        conn |> put_status(413) |> json(%{error: "too_large"})

      {:error, :rate_limited} ->
        conn |> put_status(429) |> json(%{error: "rate_limited"})

      _ ->
        conn |> put_status(400) |> json(%{error: "invalid"})
    end
  end

  @doc "GET /_refmd/federation/v1/workspaces/:workspace/attachments/:attachment/chunks/:index"
  def get_attachment_chunk(conn, %{
        "workspace" => ws_b64,
        "attachment" => att_b64,
        "index" => idx_str
      }) do
    origin = conn.assigns.s2s_origin

    with {:ok, <<_::128>> = workspace} <- Base.url_decode64(ws_b64, padding: false),
         {:ok, <<_::128>> = attachment} <- Base.url_decode64(att_b64, padding: false),
         {index, ""} when index >= 0 <- Integer.parse(idx_str),
         true <- Sync.authorized_peer?(workspace, origin),
         {:ok, data} <- Attachments.get_chunk(workspace, attachment, index) do
      conn
      |> put_resp_content_type("application/octet-stream")
      |> send_resp(200, data)
    else
      false ->
        conn |> put_status(403) |> json(%{error: "forbidden"})

      {:error, :not_found} ->
        conn |> put_status(404) |> json(%{error: "not_found"})

      _ ->
        conn |> put_status(400) |> json(%{error: "invalid"})
    end
  end

  defp parse_non_neg_int(val, _default) when is_integer(val) and val >= 0, do: val

  defp parse_non_neg_int(val, default) when is_binary(val) do
    case Integer.parse(val) do
      {n, ""} when n >= 0 -> n
      _ -> default
    end
  end

  defp parse_non_neg_int(_, default), do: default

  defp decode_hashes(list) when is_list(list) and length(list) <= 64 do
    Enum.reduce_while(list, {:ok, []}, fn item, {:ok, acc} ->
      if is_binary(item) do
        case Base.decode64(item) do
          {:ok, <<_::384>> = h} -> {:cont, {:ok, [h | acc]}}
          _ -> {:halt, {:error, :invalid}}
        end
      else
        {:halt, {:error, :invalid}}
      end
    end)
    |> case do
      {:ok, acc} -> {:ok, Enum.reverse(acc)}
      err -> err
    end
  end

  defp decode_hashes(_), do: {:error, :invalid}
end
