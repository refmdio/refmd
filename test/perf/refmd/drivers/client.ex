defmodule Refmd.Perf.Drivers.Client do
  @moduledoc false
  # Layer 3 (`L3_e2e`) full-client driver contract implemented symmetrically by
  # `Refmd.Perf.Drivers.Desktop` and `Refmd.Perf.Drivers.Web`.

  @type state :: term()
  @type samples_ms :: [float()]
  @type meta :: map()

  @callback platform() :: String.t()
  @callback start(keyword()) :: {:ok, state(), meta()}
  @callback seed_workspace(state(), map()) :: {:ok, state(), map()}
  @callback expand_tree(state(), pos_integer()) :: {:ok, state(), meta()}
  @callback verify_state(state(), map()) :: {:ok, state(), meta()}
  @callback measure_cold_boot(state(), map(), pos_integer()) ::
              {:ok, state(), samples_ms(), meta()}
  @callback measure_open_cached(state(), map(), pos_integer()) ::
              {:ok, state(), samples_ms(), meta()}
  @callback measure_typing(state(), pos_integer()) :: {:ok, state(), samples_ms(), meta()}
  @callback measure_burst_typing(state(), pos_integer()) :: {:ok, state(), samples_ms(), meta()}
  @callback measure_scroll(state(), pos_integer()) :: {:ok, state(), samples_ms(), meta()}
  @callback measure_mode_sweep(state(), pos_integer()) :: {:ok, state(), samples_ms(), meta()}
  @callback measure_workspace_switch(state(), map(), pos_integer()) ::
              {:ok, state(), samples_ms(), meta()}
  @callback measure_document_crud(state(), map(), pos_integer()) ::
              {:ok, state(), samples_ms(), meta()}
  @callback measure_search(state(), map(), map(), pos_integer()) ::
              {:ok, state(), samples_ms(), meta()}
  @callback measure_sidebar_sweep(state(), pos_integer()) :: {:ok, state(), samples_ms(), meta()}
  @callback measure_settings_cold_and_warm(state(), pos_integer(), pos_integer()) ::
              {:ok, state(), map()}
  @callback measure_workspace_dialog_cold_and_warm(state(), pos_integer(), pos_integer()) ::
              {:ok, state(), map()}
  @callback measure_overlays_sweep(state(), pos_integer()) :: {:ok, state(), samples_ms(), meta()}
  @callback measure_memory(state()) :: {:ok, state(), float(), meta()}
  @callback stop(state()) :: :ok
end
