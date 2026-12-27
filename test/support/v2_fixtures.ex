defmodule Refmd.V2Fixtures do
  @moduledoc """
  Pure-Elixir wire builders for cryptographically valid v2 accounts, workspaces,
  federated invites, and DAG authorization entries.
  """

  alias Refmd.Protocol
  alias Refmd.Sync.{Codec, ObjectType}

  require ObjectType

  @zero_hash :binary.copy(<<0>>, 48)
  # Valid FIPS-203 ML-KEM-1024 public key encoding (all-zero polynomial coefficients < q = 3329).
  @valid_kem_pk <<1::16, 1568::16, 0::size(1568)-unit(8)>>

  def labeled_hash(label, context) do
    labeled = <<
      byte_size(label)::8,
      label::binary,
      byte_size(context)::32,
      context::binary
    >>

    :crypto.hash(:sha384, labeled)
  end

  def sign_one!(seed, label, tbs) do
    {:ok, [sig]} = Protocol.mldsa87_sign_batch(seed, label, [tbs])
    <<tbs::binary, sig::binary>>
  end

  def encode_hash_vec(hashes) do
    sorted = hashes |> Enum.uniq() |> Enum.sort()
    body = IO.iodata_to_binary(sorted)
    <<byte_size(body)::16, body::binary>>
  end

  def encode_opt_server_name(nil), do: <<0::8>>

  def encode_opt_server_name(server) when is_binary(server) do
    <<1::8, byte_size(server)::8, server::binary>>
  end

  def dummy_aead_ciphertext(sender_cert) do
    <<
      1::16,
      sender_cert::binary-size(48),
      0::32,
      12::8,
      0::96,
      16::32,
      0::128
    >>
  end

  def build_account(device_count \\ 1, opts \\ []) when device_count >= 1 do
    account_id = :crypto.strong_rand_bytes(16)
    {:ok, id_seed, id_pk} = Protocol.s2s_generate_signing_key()
    {:ok, cert_seed, cert_pk} = Protocol.s2s_generate_signing_key()
    fingerprint = labeled_hash("refmd.v1.account-fingerprint", id_pk)

    auth_tbs = <<
      1::16,
      account_id::binary-size(16),
      0::64,
      @zero_hash::binary,
      1_000::64,
      1::16,
      0::32,
      id_pk::binary,
      cert_pk::binary
    >>

    auth_rec = sign_one!(id_seed, "refmd.v1.authority-record", auth_tbs)
    h0 = labeled_hash("refmd.v1.account-record-hash", auth_rec)

    {dev_records, devices, last_seq, last_hash} =
      Enum.reduce(1..device_count, {[], [], 0, h0}, fn idx, {recs, devs, prev_seq, prev_hash} ->
        seq = prev_seq + 1
        dev_id = :crypto.strong_rand_bytes(16)
        {:ok, dev_seed, dev_pk} = Protocol.s2s_generate_signing_key()

        dev_tbs = <<
          1::16,
          account_id::binary-size(16),
          seq::64,
          prev_hash::binary-size(48),
          1_000 + idx::64,
          2::16,
          dev_id::binary-size(16),
          dev_pk::binary,
          @valid_kem_pk::binary,
          1::16,
          0::8
        >>

        dev_rec = sign_one!(cert_seed, "refmd.v1.device-certificate", dev_tbs)
        dev_hash = labeled_hash("refmd.v1.account-record-hash", dev_rec)
        dev = %{id: dev_id, seed: dev_seed, pk: dev_pk, certificate: dev_hash}
        {recs ++ [dev_rec], devs ++ [dev], seq, dev_hash}
      end)

    {records, last_seq, last_hash} =
      if Keyword.get(opts, :encryption_key, false) do
        seq = last_seq + 1

        enc_tbs = <<
          1::16,
          account_id::binary-size(16),
          seq::64,
          last_hash::binary-size(48),
          1_500::64,
          4::16,
          0::32,
          @valid_kem_pk::binary
        >>

        enc_rec = sign_one!(cert_seed, "refmd.v1.account-encryption-key", enc_tbs)
        enc_hash = labeled_hash("refmd.v1.account-record-hash", enc_rec)
        {[auth_rec | dev_records] ++ [enc_rec], seq, enc_hash}
      else
        {[auth_rec | dev_records], last_seq, last_hash}
      end

    {records, final_seq, final_hash} =
      case Keyword.get(opts, :home_server) do
        nil ->
          {records, last_seq, last_hash}

        home_server when is_binary(home_server) ->
          seq = last_seq + 1

          hs_tbs = <<
            1::16,
            account_id::binary-size(16),
            seq::64,
            last_hash::binary-size(48),
            2_000::64,
            6::16,
            byte_size(home_server)::8,
            home_server::binary
          >>

          hs_rec = sign_one!(cert_seed, "refmd.v1.home-server", hs_tbs)
          hs_hash = labeled_hash("refmd.v1.account-record-hash", hs_rec)
          {records ++ [hs_rec], seq, hs_hash}
      end

    submission =
      records
      |> Enum.map(&{ObjectType.account_record(), &1})
      |> Codec.encode_submission()

    %{
      id: account_id,
      id_seed: id_seed,
      id_pk: id_pk,
      cert_seed: cert_seed,
      cert_pk: cert_pk,
      authority_generation: 0,
      fingerprint: fingerprint,
      sequence: final_seq,
      last_hash: final_hash,
      devices: devices,
      records: records,
      records_b64: Enum.map(records, &Base.encode64/1),
      initial_submission: submission
    }
  end

  def build_create_workspace(ws, owner, owner_dev) do
    wk0 = :binary.copy(<<0x42>>, 32)

    wk_id_input = <<
      ws::binary-size(16),
      0::16,
      0::16,
      owner_dev.certificate::binary-size(48),
      wk0::binary-size(32)
    >>

    wk0_id = labeled_hash("refmd.v2.workspace-key-id", wk_id_input)

    private_settings =
      <<wk0_id::binary-size(48), dummy_aead_ciphertext(owner_dev.certificate)::binary>>

    tbs = <<
      2::16,
      ws::binary-size(16),
      0::16,
      0::16,
      1_000::64,
      owner.id::binary-size(16),
      owner_dev.certificate::binary-size(48),
      owner.sequence::64,
      1::16,
      owner.fingerprint::binary-size(48),
      0::16,
      30::32,
      90::32,
      private_settings::binary,
      wk0_id::binary-size(48)
    >>

    entry = sign_one!(owner_dev.seed, "refmd.v2.authorization-entry", tbs)
    entry_hash = labeled_hash("refmd.v2.authorization-entry-hash", entry)
    sub = Codec.encode_submission([{ObjectType.authorization_entry_v2(), entry}])
    {sub, entry_hash, wk0_id}
  end

  def build_federated_invite(ws, inviter, inviter_dev, invitee, auth_heads, opts \\ []) do
    now_ms = Keyword.get(opts, :created, Refmd.Clock.now_ms())
    expires_ms = Keyword.get(opts, :expires, now_ms + 3_600_000)
    invite_id = Keyword.get(opts, :invite_id, :crypto.strong_rand_bytes(16))
    role = Keyword.get(opts, :role, :binary.copy(<<0>>, 16))
    invitee_home_server = Keyword.get(opts, :invitee_home_server, nil)
    invitee_fp = Keyword.get(opts, :invitee_fingerprint, invitee.fingerprint)

    signer_v2 = <<
      inviter_dev.certificate::binary-size(48),
      inviter.sequence::64,
      encode_hash_vec(auth_heads)::binary
    >>

    tbs = <<
      ws::binary-size(16),
      invite_id::binary-size(16),
      inviter.id::binary-size(16),
      invitee.id::binary-size(16),
      invitee_fp::binary-size(48),
      encode_opt_server_name(invitee_home_server)::binary,
      role::binary-size(16),
      now_ms::64,
      expires_ms::64,
      signer_v2::binary,
      0::8
    >>

    invite_bytes = sign_one!(inviter_dev.seed, "refmd.v2.federated-invite", tbs)
    invite_hash = labeled_hash("refmd.v2.federated-invite-hash", invite_bytes)
    {invite_bytes, invite_hash}
  end

  def build_accept_invite(ws, parents, invite_bytes, invitee, invitee_dev, opts \\ []) do
    now_ms = Keyword.get(opts, :created, Refmd.Clock.now_ms())
    invite_hash = labeled_hash("refmd.v2.federated-invite-hash", invite_bytes)

    acc_tbs = <<
      invite_hash::binary-size(48),
      ws::binary-size(16),
      invitee.id::binary-size(16),
      invitee_dev.certificate::binary-size(48),
      invitee.sequence::64,
      now_ms::64
    >>

    acceptance_bytes = sign_one!(invitee_dev.seed, "refmd.v2.invite-acceptance", acc_tbs)
    parents_vec = encode_hash_vec(parents)

    entry_tbs = <<
      2::16,
      ws::binary-size(16),
      parents_vec::binary,
      parents_vec::binary,
      now_ms::64,
      invitee.id::binary-size(16),
      invitee_dev.certificate::binary-size(48),
      invitee.sequence::64,
      15::16,
      invite_bytes::binary,
      acceptance_bytes::binary
    >>

    entry_bytes = sign_one!(invitee_dev.seed, "refmd.v2.authorization-entry", entry_tbs)
    entry_hash = labeled_hash("refmd.v2.authorization-entry-hash", entry_bytes)
    {entry_bytes, entry_hash}
  end

  def build_workspace_key_delivery_v2(
        ws,
        wk_id,
        recipient_account_id,
        sender,
        sender_dev,
        auth_heads,
        opts \\ []
      ) do
    enc_gen = Keyword.get(opts, :encryption_generation, 0)

    signer_v2 = <<
      sender_dev.certificate::binary-size(48),
      sender.sequence::64,
      encode_hash_vec(auth_heads)::binary
    >>

    sealed_hpke = <<
      1::16,
      1568::16,
      0::size(1568)-unit(8),
      48::32,
      0::size(48)-unit(8)
    >>

    tbs = <<
      ws::binary-size(16),
      wk_id::binary-size(48),
      recipient_account_id::binary-size(16),
      enc_gen::32,
      signer_v2::binary,
      sealed_hpke::binary
    >>

    sign_one!(sender_dev.seed, "refmd.v2.workspace-key", tbs)
  end
end
