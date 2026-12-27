defmodule Refmd.Sync.ObjectTypeTest do
  use ExUnit.Case, async: true

  alias Refmd.Sync.ObjectType

  require ObjectType

  test "every wire object type macro resolves to its expected integer" do
    expected = [
      {ObjectType.account_record(), 1},
      {ObjectType.recovery_backup(), 2},
      {ObjectType.enrollment_request(), 3},
      {ObjectType.scoped_keys_delivery_v2(), 10},
      {ObjectType.authorization_entry(), 16},
      {ObjectType.workspace_key_delivery(), 17},
      {ObjectType.audit_key_delivery(), 18},
      {ObjectType.resource_keys(), 19},
      {ObjectType.resource_key_excerpt(), 20},
      {ObjectType.link_keys(), 21},
      {ObjectType.guest_certificate(), 22},
      {ObjectType.guest_profile(), 23},
      {ObjectType.guest_key_delivery(), 24},
      {ObjectType.update_batch(), 25},
      {ObjectType.snapshot(), 26},
      {ObjectType.attachment_manifest(), 27},
      {ObjectType.comment_event(), 28},
      {ObjectType.audit_entry(), 29},
      {ObjectType.notification(), 30},
      {ObjectType.member_profile(), 31},
      {ObjectType.authorization_entry_v2(), 32},
      {ObjectType.workspace_key_delivery_v2(), 33},
      {ObjectType.audit_key_delivery_v2(), 34},
      {ObjectType.resource_keys_v2(), 35},
      {ObjectType.resource_key_excerpt_v2(), 36},
      {ObjectType.link_keys_v2(), 37},
      {ObjectType.guest_profile_v2(), 38},
      {ObjectType.guest_key_delivery_v2(), 39},
      {ObjectType.update_batch_v2(), 40},
      {ObjectType.snapshot_v2(), 41},
      {ObjectType.attachment_manifest_v2(), 42},
      {ObjectType.comment_event_v2(), 43},
      {ObjectType.audit_entry_v2(), 44},
      {ObjectType.notification_v2(), 45},
      {ObjectType.member_profile_v2(), 46},
      {ObjectType.resource_trash_event(), 47},
      {ObjectType.resource_purge_tombstone(), 48}
    ]

    for {actual, wire_id} <- expected do
      assert actual == wire_id
    end

    assert ObjectType.enrollment_messages() == [3, 4, 5]
    assert ObjectType.guest_content_types() == [25, 26, 27, 28, 40, 41, 42, 43]
  end

  test "type group sets partition valid wire integers and exclude out-of-range boundaries" do
    assert ObjectType.ephemeral_message_types() == [3, 4, 5, 30, 45]
    assert ObjectType.authorization_types() == [16, 32]
    assert ObjectType.workspace_state_types() == [16, 19, 21, 22, 32, 35, 36, 37, 47, 48]
    assert ObjectType.control_plane_types() == [32, 33, 34, 35, 37, 47, 48]
    assert ObjectType.v2_workspace_types() == Enum.to_list(32..48)

    member_set = MapSet.new(ObjectType.member_types())
    guest_set = MapSet.new(ObjectType.guest_types())

    assert MapSet.subset?(guest_set, member_set)

    for forbidden <- [16, 17, 18, 19, 20, 21, 22, 24, 31, 32, 33, 34, 35, 36, 37, 39, 46, 47, 48] do
      refute MapSet.member?(guest_set, forbidden)
    end

    all_sets =
      Enum.flat_map(
        [
          ObjectType.ephemeral_message_types(),
          ObjectType.authorization_types(),
          ObjectType.workspace_state_types(),
          ObjectType.control_plane_types(),
          ObjectType.v2_workspace_types(),
          ObjectType.member_types(),
          ObjectType.guest_types()
        ],
        & &1
      )
      |> MapSet.new()

    for invalid <- [-1, 0, 6, 9, 11, 15, 49, 65_535] do
      refute MapSet.member?(all_sets, invalid)
    end
  end
end
