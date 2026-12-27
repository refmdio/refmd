defmodule Refmd.Sync.CodecAndObjectTypeTest do
  use ExUnit.Case, async: true
  use ExUnitProperties

  alias Refmd.Sync.{Codec, ObjectType}

  require ObjectType

  describe "Refmd.Sync.ObjectType exhaustive classification" do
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

      # Guests may only submit a strict subset of workspace types and never auth/key types.
      assert MapSet.subset?(guest_set, member_set)

      for forbidden <- [
            16,
            17,
            18,
            19,
            20,
            21,
            22,
            24,
            31,
            32,
            33,
            34,
            35,
            36,
            37,
            39,
            46,
            47,
            48
          ] do
        refute MapSet.member?(guest_set, forbidden)
      end

      # Boundary invalid integers never appear in any category.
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

  describe "Refmd.Sync.Codec BVA and StreamData properties" do
    test "rejects empty, truncated, zero-length, and trailing-garbage submissions" do
      assert Codec.decode_submission(<<>>) == :error
      assert Codec.decode_submission(<<0, 0, 1>>) == :error
      assert Codec.decode_submission(<<0::32>>) == :error
      # Zero-length object inside non-empty submission
      assert Codec.decode_submission(<<6::32, 1::16, 0::32>>) == :error
      # Truncated object body
      assert Codec.decode_submission(<<8::32, 1::16, 10::32, 0, 1>>) == :error
      # Trailing garbage byte after valid submission
      valid = Codec.encode_submission([{1, <<42>>}])
      assert Codec.decode_submission(valid <> <<0>>) == :error
      # Declared submission length shorter than actual bytes
      assert Codec.decode_submission(<<1::32, 0, 0>>) == :error
    end

    test "enforces exact 8 MiB per-object and 16 MiB per-submission framing boundaries" do
      max_obj = Codec.max_object()
      max_sub = Codec.max_submission()
      assert max_obj == 8 * 1024 * 1024
      assert max_sub == 16 * 1024 * 1024

      # Exact 8 MiB object succeeds
      exact_obj = :binary.copy(<<0xAB>>, max_obj)
      encoded_exact = Codec.encode_submission([{25, exact_obj}])
      assert {:ok, [{25, ^exact_obj}]} = Codec.decode_submission(encoded_exact)

      # 8 MiB + 1 byte object returns :too_large
      over_obj_body = <<25::16, max_obj + 1::32, 0::8>>

      assert Codec.decode_submission(<<byte_size(over_obj_body)::32, over_obj_body::binary>>) ==
               :too_large

      # Submission header > 16 MiB returns :too_large immediately
      assert Codec.decode_submission(<<max_sub + 1::32, 0::8>>) == :too_large

      # Exact 16 MiB total submission body (two objects summing to max_sub bytes including 6B headers)
      # Each object header is 6 bytes; 2 objects = 12 header bytes.
      # Obj 1: max_obj bytes (header+body = max_obj + 6)
      # Obj 2: max_sub - (max_obj + 6) - 6 = max_obj - 12 bytes
      second_payload = :binary.copy(<<0xCD>>, max_obj - 12)
      exact_sub = Codec.encode_submission([{25, exact_obj}, {25, second_payload}])
      <<declared_len::32, _::binary>> = exact_sub
      assert declared_len == max_sub
      assert {:ok, [{25, ^exact_obj}, {25, ^second_payload}]} = Codec.decode_submission(exact_sub)
    end

    test "decode_id enforces exact 16-byte unpadded base64url" do
      id16 = :crypto.strong_rand_bytes(16)
      valid_b64 = Base.url_encode64(id16, padding: false)
      assert {:ok, ^id16} = Codec.decode_id(valid_b64)

      # Boundary lengths: 15 bytes and 17 bytes
      assert :error =
               Codec.decode_id(Base.url_encode64(:crypto.strong_rand_bytes(15), padding: false))

      assert :error =
               Codec.decode_id(Base.url_encode64(:crypto.strong_rand_bytes(17), padding: false))

      # Invalid base64url alphabet rejected
      assert :error = Codec.decode_id("invalid!base64url!id!!")
      assert :error = Codec.decode_id("")
      # Non-binary rejected
      assert :error = Codec.decode_id(nil)
      assert :error = Codec.decode_id(123)
    end

    test "encode_batch frames caught_up flag and object headers accurately" do
      empty_caught = Codec.encode_batch([], true)
      assert empty_caught == <<0::32, 1::8>>

      empty_more = Codec.encode_batch([], false)
      assert empty_more == <<0::32, 0::8>>

      batch = Codec.encode_batch([{7, 1_700_000_000_000, 25, <<1, 2, 3>>}], true)

      assert <<len::32, 7::64, 1_700_000_000_000::64, 25::16, 3::32, 1, 2, 3, 1::8>> = batch
      assert len == 25
    end

    property "submission encode/decode round-trips any non-empty list of non-empty objects" do
      obj_gen =
        gen all(
              type <- integer(0..65_535),
              bytes <- binary(min_length: 1, max_length: 256)
            ) do
          {type, bytes}
        end

      check all(objects <- list_of(obj_gen, min_length: 1, max_length: 12)) do
        encoded = Codec.encode_submission(objects)
        assert {:ok, ^objects} = Codec.decode_submission(encoded)
      end
    end

    property "decode_submission never raises on arbitrary binaries" do
      check all(bin <- binary(max_length: 512)) do
        result = Codec.decode_submission(bin)
        assert match?({:ok, _}, result) or result in [:error, :too_large]
      end
    end

    property "digest is deterministic SHA-384 (48 bytes) and sensitive to type or payload" do
      check all(
              t1 <- integer(0..65_535),
              t2 <- integer(0..65_535),
              b1 <- binary(min_length: 1, max_length: 64),
              b2 <- binary(min_length: 1, max_length: 64)
            ) do
        d1 = Codec.digest({t1, b1})
        d2 = Codec.digest({t2, b2})
        assert byte_size(d1) == 48
        assert d1 == Codec.digest({t1, b1})

        if {t1, b1} != {t2, b2} do
          refute d1 == d2
        end
      end
    end
  end
end
