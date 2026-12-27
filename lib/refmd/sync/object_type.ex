defmodule Refmd.Sync.ObjectType do
  @moduledoc """
  Wire object type numbers (`docs/sync.md`, section 3.1).

  Single source of truth shared by sync persistence, retention, channels,
  federation, and controllers. Macros allow use in pattern matches and guards.
  """

  # Account scope (v1 + v2)
  defmacro account_record, do: 1
  defmacro recovery_backup, do: 2
  defmacro enrollment_request, do: 3
  defmacro enrollment_messages, do: [3, 4, 5]
  defmacro scoped_keys_delivery_v2, do: 10

  # Workspace scope (v1)
  defmacro authorization_entry, do: 16
  defmacro workspace_key_delivery, do: 17
  defmacro audit_key_delivery, do: 18
  defmacro resource_keys, do: 19
  defmacro resource_key_excerpt, do: 20
  defmacro link_keys, do: 21
  defmacro guest_certificate, do: 22
  defmacro guest_profile, do: 23
  defmacro guest_key_delivery, do: 24
  defmacro update_batch, do: 25
  defmacro snapshot, do: 26
  defmacro attachment_manifest, do: 27
  defmacro comment_event, do: 28
  defmacro audit_entry, do: 29
  defmacro notification, do: 30
  defmacro member_profile, do: 31

  # Workspace scope (v2 DAG federation)
  defmacro authorization_entry_v2, do: 32
  defmacro workspace_key_delivery_v2, do: 33
  defmacro audit_key_delivery_v2, do: 34
  defmacro resource_keys_v2, do: 35
  defmacro resource_key_excerpt_v2, do: 36
  defmacro link_keys_v2, do: 37
  defmacro guest_profile_v2, do: 38
  defmacro guest_key_delivery_v2, do: 39
  defmacro update_batch_v2, do: 40
  defmacro snapshot_v2, do: 41
  defmacro attachment_manifest_v2, do: 42
  defmacro comment_event_v2, do: 43
  defmacro audit_entry_v2, do: 44
  defmacro notification_v2, do: 45
  defmacro member_profile_v2, do: 46
  defmacro resource_trash_event, do: 47
  defmacro resource_purge_tombstone, do: 48

  @doc "Ephemeral enrollment and notification types subject to 30-day retention cleanup."
  def ephemeral_message_types, do: [3, 4, 5, 30, 45]

  @doc "Authorization entry types (v1 + v2)."
  def authorization_types, do: [16, 32]

  @doc "Object types that mutate a workspace's verified server view."
  def workspace_state_types, do: [16, 19, 21, 22, 32, 35, 36, 37, 47, 48]

  @doc "V2 federation control-plane object types exempt from storage quota refusal (rate-limited instead)."
  def control_plane_types, do: [32, 33, 34, 35, 37, 47, 48]

  @doc "V2 workspace object types requiring `dag_v2` client capability."
  def v2_workspace_types,
    do: [32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48]

  @doc "Workspace object types a member device may submit."
  def member_types do
    [
      16,
      17,
      18,
      19,
      21,
      23,
      24,
      25,
      26,
      27,
      28,
      29,
      30,
      31,
      32,
      33,
      34,
      35,
      37,
      38,
      39,
      40,
      41,
      42,
      43,
      44,
      45,
      46,
      47,
      48
    ]
  end

  @doc "Workspace object types a guest may submit."
  def guest_types, do: [23, 25, 26, 27, 28, 29, 30, 38, 40, 41, 42, 43, 44, 45]

  @doc "Content object types visible to a guest for covered resources."
  defmacro guest_content_types, do: [25, 26, 27, 28, 40, 41, 42, 43]
end
