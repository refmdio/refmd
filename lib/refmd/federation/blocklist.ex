defmodule Refmd.Federation.Blocklist do
  @moduledoc """
  Dynamic database-backed federation server blocklist with a fast in-memory ETS
  read cache, merged into `Refmd.Federation.Config.denylist/0`.

  Refreshes periodically from PostgreSQL so updates applied via `Refmd.Admin`
  (`bin/refmd eval ...`) or from other cluster nodes take effect automatically
  without restarting, while failing closed (preserving the current cache) if
  PostgreSQL is transiently unavailable.
  """

  use GenServer

  import Ecto.Query
  require Logger

  alias Refmd.Protocol
  alias Refmd.Repo

  @table :refmd_federation_blocklist
  @refresh_interval_ms 15_000

  defmodule Entry do
    @moduledoc "Database record for a dynamically blocked federation server."

    use Ecto.Schema
    import Ecto.Changeset

    @type t :: %__MODULE__{}

    @primary_key {:server_name, :string, autogenerate: false}
    @timestamps_opts [type: :utc_datetime_usec]

    schema "federation_blocked_servers" do
      field :reason, :string
      timestamps()
    end

    def changeset(entry, attrs) do
      entry
      |> cast(attrs, [:server_name, :reason])
      |> validate_required([:server_name])
    end
  end

  def start_link(opts \\ []) do
    GenServer.start_link(__MODULE__, opts, name: __MODULE__)
  end

  @impl true
  def init(_opts) do
    :ets.new(@table, [:named_table, :public, :set, {:read_concurrency, true}])
    {:ok, %{}, {:continue, :load}}
  end

  @impl true
  def handle_continue(:load, state) do
    reload()
    schedule_refresh()
    {:noreply, state}
  end

  @impl true
  def handle_info(:refresh, state) do
    reload()
    schedule_refresh()
    {:noreply, state}
  end

  defp schedule_refresh do
    sandbox? = Application.get_env(:refmd, Refmd.Repo, [])[:pool] == Ecto.Adapters.SQL.Sandbox

    if Application.get_env(:refmd, :federation_blocklist_refresh, not sandbox?) do
      Process.send_after(self(), :refresh, @refresh_interval_ms)
    end
  end

  @doc """
  Reloads all blocked server names from PostgreSQL into the ETS cache.

  Fails closed: on a database error, existing cached blocks are preserved.
  Updates ETS without an empty-table window by inserting/updating first and
  pruning stale keys afterward.
  """
  @spec reload() :: :ok | {:error, term()}
  def reload do
    if :ets.whereis(@table) == :undefined do
      :ok
    else
      try do
        entries = Repo.all(from(e in Entry, select: {e.server_name, e.reason}))
        fresh_keys = MapSet.new(entries, &elem(&1, 0))
        Enum.each(entries, fn {server, reason} -> :ets.insert(@table, {server, reason}) end)

        @table
        |> :ets.tab2list()
        |> Enum.each(fn {server, _reason} ->
          unless MapSet.member?(fresh_keys, server), do: :ets.delete(@table, server)
        end)

        :ok
      rescue
        error ->
          Logger.warning(
            "Federation blocklist reload failed; keeping cached entries: #{inspect(error)}"
          )

          {:error, error}
      end
    end
  end

  @doc "Returns all dynamically blocked server names from the ETS cache."
  @spec servers() :: [String.t()]
  def servers do
    if :ets.whereis(@table) != :undefined do
      @table
      |> :ets.tab2list()
      |> Enum.map(&elem(&1, 0))
    else
      []
    end
  end

  @doc "Lists all blocked servers with reasons and timestamps from the database."
  @spec list() :: [Entry.t()]
  def list do
    Repo.all(from(e in Entry, order_by: [asc: e.server_name]))
  end

  @doc "Blocks a remote server name dynamically."
  @spec block(String.t(), String.t() | nil) :: {:ok, Entry.t()} | {:error, term()}
  def block(server_name, reason \\ nil) when is_binary(server_name) do
    normalized = server_name |> String.trim() |> String.downcase()

    if not Protocol.validate_server_name(normalized) do
      {:error, :invalid_server_name}
    else
      trimmed_reason =
        case reason do
          r when is_binary(r) and r != "" -> String.trim(r)
          _ -> nil
        end

      result =
        %Entry{}
        |> Entry.changeset(%{server_name: normalized, reason: trimmed_reason})
        |> Repo.insert(
          on_conflict: {:replace, [:reason, :updated_at]},
          conflict_target: :server_name,
          returning: true
        )

      with {:ok, entry} <- result do
        if :ets.whereis(@table) != :undefined do
          :ets.insert(@table, {entry.server_name, entry.reason})
        end

        {:ok, entry}
      end
    end
  end

  @doc "Unblocks a dynamically blocked remote server name."
  @spec unblock(String.t()) :: :ok | {:error, :not_found}
  def unblock(server_name) when is_binary(server_name) do
    normalized = server_name |> String.trim() |> String.downcase()

    {deleted, _} =
      from(e in Entry, where: e.server_name == ^normalized)
      |> Repo.delete_all()

    if :ets.whereis(@table) != :undefined do
      :ets.delete(@table, normalized)
    end

    if deleted > 0, do: :ok, else: {:error, :not_found}
  end
end
