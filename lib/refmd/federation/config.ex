defmodule Refmd.Federation.Config do
  @moduledoc """
  Runtime configuration and policy checks for decentralized E2EE
  federation (`Refmd.Federation`).
  """

  alias Refmd.Protocol

  @doc "Whether S2S federation endpoints and outbox delivery are enabled."
  @spec enabled?() :: boolean()
  def enabled? do
    Keyword.get(cfg(), :enabled, false) == true
  end

  @doc "Whether local v2 DAG writes are enabled (supports two-stage v1->v2 rollout)."
  @spec v2_writes_enabled?() :: boolean()
  def v2_writes_enabled? do
    Keyword.get(cfg(), :v2_writes_enabled, false) == true
  end

  @doc "The canonical logical server name of this homeserver (e.g. `refmd.io`)."
  @spec server_name() :: String.t()
  def server_name do
    case Keyword.get(cfg(), :server_name) do
      name when is_binary(name) and name != "" ->
        String.downcase(String.trim(name))

      _ ->
        endpoint_host()
    end
  end

  @doc "The delegated target `host:port` advertised by `/.well-known/refmd/server`."
  @spec delegate_server() :: String.t()
  def delegate_server do
    case Keyword.get(cfg(), :delegate_server) do
      target when is_binary(target) and target != "" ->
        String.downcase(String.trim(target))

      _ ->
        default_delegate_server()
    end
  end

  @doc "Whether loopback destinations are allowed for dev/test S2S HTTP."
  @spec allow_loopback?() :: boolean()
  def allow_loopback? do
    Keyword.get(cfg(), :allow_loopback, false) == true
  end

  @doc "Explicit CIDR exceptions for split-horizon internal federated peers."
  @spec allowed_cidrs() :: [String.t()]
  def allowed_cidrs do
    Keyword.get(cfg(), :allowed_cidrs, [])
  end

  @doc "Configured allowlist of peer server names (empty means all non-denylisted)."
  @spec allowlist() :: [String.t()]
  def allowlist do
    Keyword.get(cfg(), :allowlist, [])
  end

  @doc "Configured denylist of blocked peer server names."
  @spec denylist() :: [String.t()]
  def denylist do
    Keyword.get(cfg(), :denylist, [])
  end

  @doc "Protocol capabilities advertised to clients on `GET /api/server`."
  @spec capabilities() :: [String.t()]
  def capabilities do
    base =
      if v2_writes_enabled?() do
        ["dag_v2"]
      else
        ["dag_v2_read"]
      end

    if enabled?() do
      base ++ ["federation_v1", "presence_v2"]
    else
      base
    end
  end

  @doc """
  Checks whether `peer` is a syntactically valid, non-self remote server name
  permitted by the configured allowlist and denylist.
  """
  @spec peer_allowed?(String.t()) :: boolean()
  def peer_allowed?(peer) when is_binary(peer) do
    normalized = String.downcase(String.trim(peer))

    cond do
      normalized == "" -> false
      normalized == server_name() -> false
      not Protocol.validate_server_name(normalized) -> false
      normalized in denylist() -> false
      allowlist() != [] and normalized not in allowlist() -> false
      true -> true
    end
  end

  def peer_allowed?(_), do: false

  defp cfg, do: Application.get_env(:refmd, Refmd.Federation, [])

  defp endpoint_host do
    case Keyword.get(Application.get_env(:refmd, RefmdWeb.Endpoint, []), :url) do
      opts when is_list(opts) ->
        case Keyword.get(opts, :host) do
          host when is_binary(host) and host != "" -> String.downcase(host)
          _ -> "localhost"
        end

      _ ->
        "localhost"
    end
  end

  defp default_delegate_server do
    url = Keyword.get(Application.get_env(:refmd, RefmdWeb.Endpoint, []), :url) || []
    host = Keyword.get(url, :host) || server_name()
    port = Keyword.get(url, :port, 443)
    "#{String.downcase(host)}:#{port}"
  end
end
