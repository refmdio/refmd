defmodule Refmd.Cluster do
  @moduledoc """
  Erlang distribution for a redundant deployment (`docs/operations.md`,
  section 4). Releases start without distribution, so that no cookie,
  including one built into an image, grants access to a node. When
  `DNS_CLUSTER_QUERY` or `REFMD_CLUSTER_STRATEGY=postgres` is configured,
  each node starts distribution here, named by its address, with the
  `RELEASE_COOKIE` that every node shares.
  """

  require Logger

  @doc "Returns `:postgres`, `{:dns, query}`, or `:disabled`."
  @spec mode() :: :postgres | {:dns, String.t()} | :disabled
  def mode do
    strategy = Application.get_env(:refmd, :cluster_strategy)
    query = Application.get_env(:refmd, :dns_cluster_query)

    cond do
      strategy == :postgres or query == "postgres" -> :postgres
      is_binary(query) and query != "" -> {:dns, query}
      true -> :disabled
    end
  end

  @doc "Starts distribution if the deployment is clustered and it is not running."
  @spec start() :: :ok
  def start do
    cond do
      mode() == :disabled or Node.alive?() ->
        :ok

      true ->
        cookie =
          System.get_env("RELEASE_COOKIE") ||
            raise "RELEASE_COOKIE must be set when clustering is enabled"

        address = System.get_env("REFMD_NODE_ADDRESS") || own_address()
        # The release starts the VM with RELEASE_COOKIE as its cookie, so
        # distribution uses it and never reads or writes ~/.erlang.cookie;
        # setting it again only guards against a VM started otherwise.
        {:ok, _} = Node.start(:"refmd@#{address}", name_domain: :longnames)
        Node.set_cookie(String.to_atom(cookie))
        Logger.info("Distribution started as #{Node.self()}")
        :ok
    end
  end

  # The first IPv4 address of a non-loopback interface that is up.
  defp own_address do
    {:ok, interfaces} = :inet.getifaddrs()

    interfaces
    |> Enum.flat_map(fn {_name, options} ->
      if :up in Keyword.get(options, :flags, []) and
           :loopback not in Keyword.get(options, :flags, []),
         do: for({:addr, {_, _, _, _} = address} <- options, do: address),
         else: []
    end)
    |> case do
      [address | _] -> address |> :inet.ntoa() |> to_string()
      [] -> raise "no network address found; set REFMD_NODE_ADDRESS"
    end
  end
end
