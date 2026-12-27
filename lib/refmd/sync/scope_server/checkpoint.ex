defmodule Refmd.Sync.ScopeServer.Checkpoint do
  @moduledoc false

  alias Refmd.Protocol
  alias Refmd.Sync.{Codec, ObjectType, Objects, ScopeStore}

  require Logger
  require ObjectType

  @checkpoint_dirty_threshold 64

  @doc """
  Brings `state.view` up to `last` stored position, restoring from a binary
  checkpoint in `scope_checkpoints` when valid or replaying stored objects.
  """
  def catch_up(%{position: position} = state, last, _subscribe_fn, _account_view_fn)
      when position >= last and (state.view != nil or state.kind == :workspace) and last > 0,
      do: {:ok, state}

  def catch_up(%{kind: :workspace} = state, 0, _subscribe_fn, _account_view_fn),
    do: {:ok, state}

  def catch_up(%{kind: :account, view: nil} = state, 0, _subscribe_fn, _account_view_fn) do
    {:ok, %{state | view: Protocol.account_view_new(state.id), position: 0}}
  end

  def catch_up(%{kind: :account, view: nil} = state, last, _subscribe_fn, _account_view_fn) do
    case try_restore_account_checkpoint(state, last) do
      {:ok, restored_state} -> {:ok, restored_state}
      :fallback -> replay_account_from_scratch(state, last)
    end
  end

  def catch_up(%{kind: :account} = state, last, _subscribe_fn, _account_view_fn) do
    rows = ScopeStore.stored(state, account_state_types())

    case apply_account_rows(state, rows) do
      {:ok, state} ->
        state = %{
          state
          | position: max(state.position, last),
            dirty_state_count: state.dirty_state_count + length(rows)
        }

        {:ok, maybe_checkpoint_inline(state)}

      error ->
        error
    end
  end

  def catch_up(%{kind: :workspace, view: nil} = state, last, subscribe_fn, account_view_fn) do
    case try_restore_workspace_checkpoint(state, last, subscribe_fn, account_view_fn) do
      {:ok, restored_state} ->
        {:ok, restored_state}

      {:fallback, fallback_state} ->
        replay_workspace_from_scratch(fallback_state, last, subscribe_fn, account_view_fn)
    end
  end

  def catch_up(%{kind: :workspace} = state, last, subscribe_fn, account_view_fn) do
    new_accounts =
      state.id
      |> ScopeStore.workspace_account_ids(state.position)
      |> MapSet.difference(state.accounts)

    state =
      if MapSet.size(new_accounts) > 0 do
        # Subscribe BEFORE reading AccountViews so no concurrent account update
        # can slip between reading the view and subscribing to its topic.
        state = subscribe_fn.(state, new_accounts)

        for acct <- ScopeStore.existing_account_scopes(MapSet.to_list(new_accounts)) do
          with {:ok, account_view} when account_view != nil <- account_view_fn.(acct) do
            Protocol.federated_workspace_view_update_account(state.view, account_view)
          end
        end

        %{state | accounts: MapSet.union(state.accounts, new_accounts)}
      else
        state
      end

    delta = ScopeStore.stored(state, ObjectType.workspace_state_types())
    pairs = Enum.map(delta, fn {_pos, type, bytes} -> {type, bytes} end)

    case Protocol.federated_workspace_view_replay_stored(state.view, pairs) do
      :ok ->
        state = %{
          state
          | position: max(state.position, last),
            dirty_state_count: state.dirty_state_count + length(delta)
        }

        {:ok, maybe_checkpoint_inline(state)}

      {:error, reason} ->
        {:error, reason}
    end
  end

  @doc "Updates `dirty_state_count` after a successful commit and flushes inline at threshold."
  def after_commit(state, objects) do
    mutations = count_state_mutations(state.kind, objects)

    if mutations > 0 do
      %{state | dirty_state_count: state.dirty_state_count + mutations}
      |> maybe_checkpoint_inline()
    else
      state
    end
  end

  @doc "Persists an inline binary checkpoint once `dirty_state_count >= 64`."
  def maybe_checkpoint_inline(%{dirty_state_count: dirty} = state)
      when dirty >= @checkpoint_dirty_threshold do
    persist_checkpoint_safe(state)
  end

  def maybe_checkpoint_inline(state), do: state

  @doc "Flushes or advances the persisted checkpoint on idle timeout or clean shutdown."
  def flush_checkpoint_safe(state) do
    flush_checkpoint(state)
  rescue
    error ->
      Logger.warning(
        "scope checkpoint flush failed for #{state.kind}: #{Exception.message(error)}"
      )

      state
  catch
    kind, reason ->
      Logger.warning(
        "scope checkpoint flush caught #{inspect(kind)} for #{state.kind}: #{inspect(reason)}"
      )

      state
  end

  defp try_restore_account_checkpoint(state, last) do
    current_version = Protocol.checkpoint_format_version()

    with %{format_version: ^current_version, position: cp_pos, bytes: bytes}
         when cp_pos > 0 and cp_pos <= last <- ScopeStore.load_checkpoint(:account, state.id),
         {:ok, view} <- Protocol.account_view_from_checkpoint(state.id, bytes) do
      base = %{
        state
        | view: view,
          position: cp_pos,
          checkpoint_position: cp_pos,
          dirty_state_count: 0
      }

      delta = ScopeStore.stored(base, account_state_types())

      case apply_account_rows(base, delta) do
        {:ok, caught_up} ->
          caught_up = %{caught_up | position: max(caught_up.position, last)}

          caught_up =
            cond do
              delta != [] -> persist_checkpoint_safe(caught_up)
              last > cp_pos -> advance_or_persist_checkpoint_safe(caught_up)
              true -> caught_up
            end

          {:ok, caught_up}

        {:error, _} ->
          :fallback
      end
    else
      _ -> :fallback
    end
  end

  defp replay_account_from_scratch(state, last) do
    fresh = %{
      state
      | view: Protocol.account_view_new(state.id),
        position: 0,
        checkpoint_position: 0,
        dirty_state_count: 0
    }

    rows = ScopeStore.stored(fresh, account_state_types())

    case apply_account_rows(fresh, rows) do
      {:ok, caught_up} ->
        caught_up = %{caught_up | position: max(caught_up.position, last)}
        caught_up = if last > 0, do: persist_checkpoint_safe(caught_up), else: caught_up
        {:ok, caught_up}

      error ->
        error
    end
  end

  defp apply_account_rows(state, rows) do
    Enum.reduce_while(rows, {:ok, state}, fn {position, type, bytes}, {:ok, acc} ->
      case Protocol.account_view_apply(acc.view, Codec.encode_submission([{type, bytes}])) do
        {:ok, _} -> {:cont, {:ok, %{acc | position: position}}}
        {:error, reason} -> {:halt, {:error, reason}}
      end
    end)
  end

  defp try_restore_workspace_checkpoint(state, last, subscribe_fn, account_view_fn) do
    current_version = Protocol.checkpoint_format_version()

    case ScopeStore.load_checkpoint(:workspace, state.id) do
      %{
        format_version: ^current_version,
        position: cp_pos,
        account_ids: cp_account_ids,
        bytes: bytes
      }
      when cp_pos > 0 and cp_pos <= last ->
        accounts =
          cp_account_ids
          |> MapSet.new()
          |> MapSet.union(ScopeStore.workspace_account_ids(state.id, cp_pos))

        # Subscribe to account log topics BEFORE reading AccountViews to prevent
        # any race window with concurrent account revocations/rotations.
        state = subscribe_fn.(%{state | accounts: accounts}, accounts)
        account_views = load_existing_account_views(accounts, account_view_fn)

        with {:ok, view} <-
               Protocol.federated_workspace_view_from_checkpoint(state.id, bytes, account_views) do
          delta =
            ScopeStore.stored(%{state | position: cp_pos}, ObjectType.workspace_state_types())

          pairs = Enum.map(delta, fn {_pos, type, obj_bytes} -> {type, obj_bytes} end)

          case Protocol.federated_workspace_view_replay_stored(view, pairs) do
            :ok ->
              restored = %{
                state
                | view: view,
                  position: last,
                  checkpoint_position: cp_pos,
                  dirty_state_count: length(delta)
              }

              restored =
                cond do
                  delta != [] -> persist_checkpoint_safe(restored)
                  last > cp_pos -> advance_or_persist_checkpoint_safe(restored)
                  true -> restored
                end

              {:ok, restored}

            {:error, _} ->
              {:fallback, %{state | accounts: MapSet.new()}}
          end
        else
          _ -> {:fallback, %{state | accounts: MapSet.new()}}
        end

      _ ->
        {:fallback, state}
    end
  end

  defp replay_workspace_from_scratch(state, last, subscribe_fn, account_view_fn) do
    accounts = ScopeStore.workspace_account_ids(state.id, 0)

    # Subscribe BEFORE reading AccountViews so no concurrent account update is missed.
    state =
      %{
        state
        | view: nil,
          position: 0,
          checkpoint_position: 0,
          dirty_state_count: 0,
          accounts: accounts
      }
      |> subscribe_fn.(accounts)

    case ScopeStore.stored(state, ObjectType.workspace_state_types()) do
      [] ->
        {:ok, %{state | position: last}}

      [{_first_pos, first_type, first_bytes} | rest] ->
        account_views = load_existing_account_views(accounts, account_view_fn)

        with {:ok, view} <-
               Objects.apply_workspace_object(nil, first_type, first_bytes, account_views),
             pairs = Enum.map(rest, fn {_pos, type, bytes} -> {type, bytes} end),
             :ok <- Protocol.federated_workspace_view_replay_stored(view, pairs) do
          replayed = %{
            state
            | view: view,
              position: last,
              dirty_state_count: 1 + length(rest)
          }

          {:ok, persist_checkpoint_safe(replayed)}
        else
          {:error, reason} -> {:error, reason}
        end
    end
  end

  defp load_existing_account_views(accounts, account_view_fn) do
    accounts
    |> MapSet.to_list()
    |> ScopeStore.existing_account_scopes()
    |> Enum.flat_map(fn acct ->
      case account_view_fn.(acct) do
        {:ok, v} when v != nil -> [v]
        _ -> []
      end
    end)
  end

  defp account_state_types, do: [ObjectType.account_record(), ObjectType.recovery_backup()]

  defp count_state_mutations(:account, objects) do
    state_types = account_state_types()
    Enum.count(objects, fn {type, _} -> type in state_types end)
  end

  defp count_state_mutations(:workspace, objects) do
    state_types = ObjectType.workspace_state_types()
    Enum.count(objects, fn {type, _} -> type in state_types end)
  end

  defp persist_checkpoint_safe(state) do
    persist_checkpoint(state)
  rescue
    error ->
      Logger.warning(
        "scope checkpoint persist failed for #{state.kind}: #{Exception.message(error)}"
      )

      state
  catch
    kind, reason ->
      Logger.warning(
        "scope checkpoint persist caught #{inspect(kind)} for #{state.kind}: #{inspect(reason)}"
      )

      state
  end

  defp advance_or_persist_checkpoint_safe(state) do
    advance_or_persist_checkpoint(state)
  rescue
    error ->
      Logger.warning(
        "scope checkpoint advance failed for #{state.kind}: #{Exception.message(error)}"
      )

      state
  catch
    kind, reason ->
      Logger.warning(
        "scope checkpoint advance caught #{inspect(kind)} for #{state.kind}: #{inspect(reason)}"
      )

      state
  end

  defp persist_checkpoint(%{view: nil} = state), do: state
  defp persist_checkpoint(%{position: pos} = state) when pos <= 0, do: state

  defp persist_checkpoint(%{kind: :account, id: id, view: view, position: pos} = state) do
    bytes = Protocol.account_view_to_checkpoint(view)
    ScopeStore.put_checkpoint(:account, id, pos, [], bytes)
    %{state | checkpoint_position: pos, dirty_state_count: 0}
  end

  defp persist_checkpoint(
         %{kind: :workspace, id: id, view: view, position: pos, accounts: accounts} = state
       ) do
    bytes = Protocol.federated_workspace_view_to_checkpoint(view)
    account_ids = accounts |> MapSet.to_list() |> Enum.sort()
    ScopeStore.put_checkpoint(:workspace, id, pos, account_ids, bytes)
    %{state | checkpoint_position: pos, dirty_state_count: 0}
  end

  defp advance_or_persist_checkpoint(%{view: nil} = state), do: state
  defp advance_or_persist_checkpoint(%{position: pos} = state) when pos <= 0, do: state

  defp advance_or_persist_checkpoint(%{checkpoint_position: cp_pos} = state) when cp_pos <= 0 do
    persist_checkpoint(state)
  end

  defp advance_or_persist_checkpoint(state) do
    case ScopeStore.advance_checkpoint_position(
           state.kind,
           state.id,
           state.position,
           state.checkpoint_position
         ) do
      :ok -> %{state | checkpoint_position: state.position, dirty_state_count: 0}
      :missing -> persist_checkpoint(state)
    end
  end

  defp flush_checkpoint(%{view: nil} = state), do: state
  defp flush_checkpoint(%{position: pos} = state) when pos <= 0, do: state

  defp flush_checkpoint(state) do
    cond do
      state.checkpoint_position == 0 or state.dirty_state_count > 0 ->
        persist_checkpoint(state)

      state.position > state.checkpoint_position ->
        advance_or_persist_checkpoint(state)

      true ->
        state
    end
  end
end
