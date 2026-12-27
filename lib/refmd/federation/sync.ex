defmodule Refmd.Federation.Sync do
  @moduledoc """
  Public facade for full-mesh S2S workspace replication, join handshake, causal
  DAG backfill, manifest-verified remote attachment chunk fetching, peer
  membership tracking, and 30-day removal proofs.
  """

  alias Refmd.Federation.Sync.{Attachments, Peers, RemovalProofs, Replication}

  defdelegate authorized_peer?(workspace, origin_server), to: Peers
  defdelegate register_peer(workspace, server_name), to: Peers
  defdelegate list_peers(workspace), to: Peers
  defdelegate reconcile_peers_and_leave(workspace, view, opts \\ []), to: Peers
  defdelegate delete_workspace(workspace), to: Peers
  defdelegate delete_expired_records(now), to: Peers

  @doc false
  defdelegate handle_last_local_member_left(workspace), to: RemovalProofs
  defdelegate stored_removal_proof(workspace, account), to: RemovalProofs

  defdelegate handle_join(origin_server, workspace, params), to: Replication
  defdelegate import_join_state(workspace, origin_server, payload), to: Replication
  defdelegate receive_transaction(origin_server, txn_id, payload), to: Replication
  defdelegate export_state(workspace, opts \\ []), to: Replication
  defdelegate export_missing(workspace, known_heads, limit), to: Replication
  defdelegate backfill_from_peer(workspace, peer_server), to: Replication

  defdelegate fetch_remote_chunk(workspace, attachment, index), to: Attachments
end
