defmodule Refmd.ScenarioFixtures do
  @moduledoc """
  Cached access to protocol scenario fixtures (`sync_scenario.json`,
  `removal_scenario.json`) and shared helpers for submitting scenario steps
  and resetting supervised scope servers between tests.
  """

  alias Refmd.Sync.Scopes

  @sync_key {__MODULE__, :sync_scenario}
  @removal_key {__MODULE__, :removal_scenario}

  @doc "Returns the parsed JSON map for `test/fixtures/sync_scenario.json` (cached)."
  @spec sync_scenario() :: map()
  def sync_scenario do
    load_cached(@sync_key, "test/fixtures/sync_scenario.json")
  end

  @doc "Returns the parsed JSON map for `test/fixtures/removal_scenario.json` (cached)."
  @spec removal_scenario() :: map()
  def removal_scenario do
    load_cached(@removal_key, "test/fixtures/removal_scenario.json")
  end

  @doc "Returns decoded binary IDs and steps for `sync_scenario.json`."
  @spec decoded_sync_scenario() :: %{
          owner: binary(),
          member: binary(),
          workspace: binary(),
          resource: binary(),
          steps: [map()]
        }
  def decoded_sync_scenario do
    scenario = sync_scenario()

    %{
      owner: Base.decode64!(scenario["owner"]),
      member: Base.decode64!(scenario["member"]),
      workspace: Base.decode64!(scenario["workspace"]),
      resource: Base.decode64!(scenario["resource"]),
      steps:
        Enum.map(scenario["steps"], fn step ->
          step
          |> Map.update!("id", &Base.decode64!/1)
          |> Map.update!("submission", &Base.decode64!/1)
        end)
    }
  end

  @doc "Submits a single scenario step (raw base64 or decoded binary) via `Scopes.submit/4`."
  @spec submit_step(map(), binary() | nil) :: {:ok, [pos_integer()]} | {:error, map()}
  def submit_step(step, default_principal \\ nil) do
    kind = String.to_existing_atom(step["scope"])
    id = decode_if_b64(step["id"], 16)
    submission = decode_if_b64_submission(step["submission"])
    principal = if kind == :account, do: id, else: default_principal
    Scopes.submit(kind, id, submission, principal)
  end

  @doc "Terminates all active `Refmd.Sync.ScopeSupervisor` children."
  @spec reset_scope_servers() :: :ok
  def reset_scope_servers do
    for {_, pid, _, _} <- DynamicSupervisor.which_children(Refmd.Sync.ScopeSupervisor) do
      DynamicSupervisor.terminate_child(Refmd.Sync.ScopeSupervisor, pid)
    end

    :ok
  end

  @doc "Encodes a binary scope/account/workspace identifier as unpadded base64url."
  @spec id64(binary()) :: String.t()
  def id64(id) when is_binary(id), do: Base.url_encode64(id, padding: false)

  defp load_cached(key, path) do
    case :persistent_term.get(key, :miss) do
      :miss ->
        data = path |> File.read!() |> Jason.decode!()
        :persistent_term.put(key, data)
        data

      data ->
        data
    end
  end

  defp decode_if_b64(<<_::128>> = bin, 16), do: bin
  defp decode_if_b64(b64, _size) when is_binary(b64), do: Base.decode64!(b64)

  defp decode_if_b64_submission(bin) when is_binary(bin) do
    case Base.decode64(bin) do
      {:ok, decoded} -> decoded
      :error -> bin
    end
  end
end
