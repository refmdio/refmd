defmodule Refmd.Sync.ObjectType do
  @moduledoc """
  Wire object type numbers (`docs/sync.md`, section 3.1).

  Single source of truth shared by sync persistence, retention, channels, and
  controllers. Macros allow use in pattern matches and guards.
  """

  defmacro account_record, do: 1
  defmacro recovery_backup, do: 2
  defmacro enrollment_request, do: 3
  defmacro enrollment_messages, do: [3, 4, 5]

  defmacro authorization_entry, do: 16
  defmacro resource_keys, do: 19
  defmacro resource_key_excerpt, do: 20
  defmacro link_keys, do: 21
  defmacro guest_certificate, do: 22
  defmacro guest_profile, do: 23
  defmacro guest_key_delivery, do: 24
  defmacro update_batch, do: 25
  defmacro snapshot, do: 26
  defmacro attachment_manifest, do: 27
  defmacro notification, do: 30

  @doc "Object types that mutate a workspace's verified server view."
  def workspace_state_types, do: [16, 19, 21, 22]

  @doc "Workspace object types a member device may submit."
  def member_types, do: [16, 17, 18, 19, 21, 23, 24, 25, 26, 27, 28, 29, 30, 31]

  @doc "Workspace object types a guest may submit."
  def guest_types, do: [23, 25, 26, 27, 28, 29, 30]

  @doc "Content object types visible to a guest for covered resources."
  defmacro guest_content_types, do: [25, 26, 27, 28]
end
