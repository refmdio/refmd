//! Equivalence Partitioning (EP), Boundary Value Analysis (BVA), and Decision
//! Table matrices for `refmd-protocol`.

use std::collections::BTreeMap;

use refmd_protocol::account::{
    AccountLog, AccountRecord, AccountRecordBody, AccountRecordContent, AuthorityRecord,
    DeviceCertificate, DeviceKind, DeviceRevocation, RecoveryKey, ScopeEntry, account_fingerprint,
    account_record_hash,
};
use refmd_protocol::authorization::{
    AuthorizationEntryContent, AuthorizationLog, CreateWorkspace, EncryptedMetadata, Operation,
    Permission, Permissions, RemoveMember, RoleDefinition, ShareLevel, WorkspaceSettings,
    required_for_level,
};
use refmd_protocol::federation::{
    AddMemberV2, AuthorizationEntryContentV2, CreateWorkspaceV2, EncryptedMetadataV2,
    FederatedHandle, FederatedWorkspaceView, OperationV2, RoleDefinitionV2, WorkspaceSettingsV2,
    is_valid_handle_localpart, is_valid_server_name,
};
use refmd_protocol::policy::{
    SENDER_COUNTER_LIMIT, V2WriteMode, V2WriteModeInput, can_use_workspace_key_v2,
    evaluate_v2_write_mode, is_valid_handle_localpart_syntax, is_valid_server_host_bytes,
    is_valid_server_port_bytes, pack_recovery_five_bits, reserve_counter_batch,
    unpack_recovery_280,
};
use refmd_protocol::suite::{ContentSuite, KemSuite, SignatureSuite, kem, signature};
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::codec::{MAX_STRUCTURE_SIZE, prefix_size};
use refmd_protocol::wire::label::{SignatureLabel, signature as sig_label};
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{
    AeadCiphertext, Decode, Encode, Error, Hash, Id, KemPublicKey, Reader, SignaturePublicKey,
    Writer, decode, encode,
};
use rstest::rstest;

// ============================================================================
// 1. Handle & Server Hostname BVA
// ============================================================================

#[rstest]
#[case::len_0("", false)]
#[case::len_1("a", false)]
#[case::len_2("ab", false)]
#[case::len_3_min_valid("abc", true)]
#[case::len_32_max_valid("a123456789012345678901234567890z", true)]
#[case::len_33_over_max("a1234567890123456789012345678901z", false)]
#[case::consecutive_dots("a..b", false)]
#[case::leading_dot(".abc", false)]
#[case::trailing_dot("abc.", false)]
#[case::leading_hyphen("-abc", false)]
#[case::trailing_hyphen("abc-", false)]
#[case::leading_underscore("_abc", false)]
#[case::trailing_underscore("abc_", false)]
#[case::valid_inner_punctuation("a.b_c-d", true)]
#[case::uppercase_rejected_by_syntax("Abc", false)]
#[case::non_ascii_rejected("ab\u{00e9}", false)]
#[case::reserved_admin("admin", false)]
#[case::reserved_server("server", false)]
fn handle_localpart_bva(#[case] input: &str, #[case] expected: bool) {
    assert_eq!(
        is_valid_handle_localpart(input),
        expected,
        "input={input:?}"
    );
    if expected {
        assert!(is_valid_handle_localpart_syntax(input.as_bytes()));
    }
}

#[rstest]
#[case::empty_host("", false)]
#[case::single_label("localhost", false)]
#[case::min_valid_two_labels("a.b", true)]
#[case::label_len_63_valid(&format!("{}.com", "a".repeat(63)), true)]
#[case::label_len_64_invalid(&format!("{}.com", "a".repeat(64)), false)]
#[case::trailing_dot("example.com.", false)]
#[case::leading_dot(".example.com", false)]
#[case::empty_middle_label("a..com", false)]
#[case::leading_hyphen_label("-a.com", false)]
#[case::trailing_hyphen_label("a-.com", false)]
#[case::ipv4_literal("127.0.0.1", false)]
#[case::ipv6_literal("[::1]", false)]
#[case::all_numeric_tld("example.123", false)]
#[case::uppercase_rejected("Example.com", false)]
fn server_host_bva(#[case] host: &str, #[case] expected: bool) {
    assert_eq!(
        is_valid_server_host_bytes(host.as_bytes()),
        expected,
        "host={host:?}"
    );
}

#[rstest]
#[case::port_empty("", false)]
#[case::port_0("0", false)]
#[case::port_1_privileged("1", false)]
#[case::port_80_privileged("80", false)]
#[case::port_442("442", false)]
#[case::port_443_https("443", true)]
#[case::port_444("444", false)]
#[case::port_1023("1023", false)]
#[case::port_1024_min_unpriv("1024", true)]
#[case::port_65535_max("65535", true)]
#[case::port_65536_overflow("65536", false)]
#[case::port_leading_zero("0443", false)]
#[case::port_non_digit("84a8", false)]
fn server_port_bva(#[case] port: &str, #[case] expected: bool) {
    assert_eq!(
        is_valid_server_port_bytes(port.as_bytes()),
        expected,
        "port={port:?}"
    );
    let full = format!("example.com:{port}");
    assert_eq!(is_valid_server_name(full.as_bytes()), expected);
}

#[rstest]
#[case::canonical_valid("@alice:example.com", Some("@alice:example.com"))]
#[case::uppercase_normalized("@Alice:Example.COM:8448", Some("@alice:example.com:8448"))]
#[case::missing_at("alice:example.com", None)]
#[case::missing_colon("@alice", None)]
#[case::short_localpart("@ab:example.com", None)]
#[case::ip_host("@alice:127.0.0.1", None)]
#[case::port_80_rejected("@alice:example.com:80", None)]
#[case::port_65536_rejected("@alice:example.com:65536", None)]
fn federated_handle_parse_bva(#[case] raw: &str, #[case] expected: Option<&str>) {
    let parsed = FederatedHandle::parse(raw).map(|h| h.to_canonical());
    assert_eq!(parsed.as_deref(), expected);
}

// ============================================================================
// 2. Wire Framing & Ceiling BVA
// ============================================================================

#[rstest]
#[case::zero(0, 1)]
#[case::one(1, 1)]
#[case::u8_max(255, 1)]
#[case::u8_max_plus_1(256, 2)]
#[case::u16_max(65535, 2)]
#[case::u16_max_plus_1(65536, 4)]
#[case::u32_max(u32::MAX as u64, 4)]
fn wire_prefix_size_bva(#[case] ceiling: u64, #[case] expected_bytes: usize) {
    assert_eq!(prefix_size(ceiling), expected_bytes);
}

struct OpaqueBlob(Vec<u8>);

impl Encode for OpaqueBlob {
    fn encode(&self, writer: &mut Writer) {
        writer.opaque(MAX_STRUCTURE_SIZE as u64, &self.0);
    }
}

impl Decode for OpaqueBlob {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self(reader.opaque(0, MAX_STRUCTURE_SIZE as u64)?.to_vec()))
    }
}

#[test]
fn wire_max_structure_size_exact_boundary() {
    // 4-byte length prefix + payload = exact MAX_STRUCTURE_SIZE
    let exact_payload = vec![0x42u8; MAX_STRUCTURE_SIZE - 4];
    let encoded_exact = encode(&OpaqueBlob(exact_payload));
    assert_eq!(encoded_exact.len(), MAX_STRUCTURE_SIZE);
    let decoded: OpaqueBlob = decode(&encoded_exact).expect("exact MAX_STRUCTURE_SIZE must decode");
    assert_eq!(decoded.0.len(), MAX_STRUCTURE_SIZE - 4);

    // MAX_STRUCTURE_SIZE + 1 must return Error::TooLarge immediately
    let mut over = encoded_exact;
    over.push(0x00);
    assert_eq!(over.len(), MAX_STRUCTURE_SIZE + 1);
    assert_eq!(decode::<OpaqueBlob>(&over).err(), Some(Error::TooLarge));
}

#[test]
fn wire_truncation_trailing_bytes_and_invalid_presence() {
    let id = Id([7u8; 16]);
    let raw = encode(&id);
    // Truncated by 1 byte
    assert_eq!(decode::<Id>(&raw[..raw.len() - 1]), Err(Error::Truncated));
    // Empty input
    assert_eq!(decode::<Id>(&[]), Err(Error::Truncated));
    // Trailing byte
    let mut with_trailing = raw.clone();
    with_trailing.push(0);
    assert_eq!(decode::<Id>(&with_trailing), Err(Error::TrailingBytes));

    // Invalid optional presence byte (only 0 and 1 are valid)
    let mut r = Reader::new(&[2u8]);
    assert_eq!(r.optional::<Id>(), Err(Error::InvalidPresence(2)));
    let mut r_ff = Reader::new(&[0xffu8]);
    assert_eq!(r_ff.optional::<Id>(), Err(Error::InvalidPresence(0xff)));
}

// ============================================================================
// 3. Permission Bitmask BVA & Exhaustive Variant Match
// ============================================================================

#[rstest]
#[case::empty(0x0000, Ok(0))]
#[case::lowest_bit_edit(0x0001, Ok(1))]
#[case::highest_valid_bit_export(1 << 14, Ok(1))]
#[case::all_valid_bits(0x7fff, Ok(15))]
#[case::reserved_high_bit_only(0x8000, Err(Error::InvalidValue))]
#[case::all_bits_including_reserved(0xffff, Err(Error::InvalidValue))]
fn permission_bitmask_bva(#[case] bits: u16, #[case] expected_count: Result<usize, Error>) {
    let parsed = Permissions::from_bits(bits);
    match expected_count {
        Ok(count) => {
            let perms = parsed.expect("valid permission bits");
            assert_eq!(perms.bits(), bits);
            assert_eq!(perms.iter().count(), count);
            // Wire round-trip must preserve exact bits.
            let wire = encode(&perms);
            assert_eq!(decode::<Permissions>(&wire), Ok(perms));
        }
        Err(err) => {
            assert_eq!(parsed, Err(err));
            // Wire decoder must also reject reserved high bits.
            let wire = bits.to_be_bytes();
            assert_eq!(decode::<Permissions>(&wire), Err(err));
        }
    }
}

#[test]
fn permission_exhaustive_non_wildcard_match_and_bit_uniqueness() {
    let mut seen_bits = 0u16;
    for perm in Permission::ALL {
        // Exhaustive non-wildcard match guarantees compile-time failure if a
        // new Permission variant is ever added without updating tests.
        let expected_name = match perm {
            Permission::Edit => "edit",
            Permission::Delete => "delete",
            Permission::Purge => "purge",
            Permission::Comment => "comment",
            Permission::ManageComments => "manage_comments",
            Permission::Share => "share",
            Permission::ManageSharing => "manage_sharing",
            Permission::Publish => "publish",
            Permission::ViewAudit => "view_audit",
            Permission::ManageMembers => "manage_members",
            Permission::ManageRoles => "manage_roles",
            Permission::ManageWorkspace => "manage_workspace",
            Permission::Automation => "automation",
            Permission::PersonalPlugins => "personal_plugins",
            Permission::Export => "export",
        };
        assert_eq!(perm.name(), expected_name);
        let single = Permissions::of(&[perm]);
        assert_eq!(single.bits().count_ones(), 1);
        assert_eq!(seen_bits & single.bits(), 0, "duplicate bit for {perm:?}");
        seen_bits |= single.bits();
    }
    assert_eq!(seen_bits, Permissions::ALL.bits());
    assert_eq!(
        required_for_level(ShareLevel::View),
        Permissions::of(&[Permission::Share])
    );
    assert!(required_for_level(ShareLevel::Edit).contains(Permission::Edit));
}

// ============================================================================
// 4. Counter Batch Reservation BVA
// ============================================================================

#[rstest]
#[case::zero_count_rejected(None, 0, Err(Error::InvalidValue))]
#[case::one_from_none(None, 1, Ok((0, 1)))]
#[case::limit_minus_one_from_none(None, SENDER_COUNTER_LIMIT - 1, Ok((0, SENDER_COUNTER_LIMIT - 1)))]
#[case::exact_limit_from_none(None, SENDER_COUNTER_LIMIT, Ok((0, SENDER_COUNTER_LIMIT)))]
#[case::limit_plus_one_rejected(None, SENDER_COUNTER_LIMIT + 1, Err(Error::InvalidValue))]
#[case::exact_fit_in_same_generation(Some((0, SENDER_COUNTER_LIMIT - 1)), 1, Ok((0, SENDER_COUNTER_LIMIT)))]
#[case::rollover_to_next_generation(Some((0, SENDER_COUNTER_LIMIT)), 1, Ok((1, 1)))]
#[case::rollover_from_u32_max_minus_one(Some((u32::MAX - 1, SENDER_COUNTER_LIMIT)), 1, Ok((u32::MAX, 1)))]
#[case::exact_fit_in_u32_max_generation(Some((u32::MAX, SENDER_COUNTER_LIMIT - 1)), 1, Ok((u32::MAX, SENDER_COUNTER_LIMIT)))]
#[case::overflow_at_u32_max_refused(Some((u32::MAX, SENDER_COUNTER_LIMIT)), 1, Err(Error::InvalidValue))]
fn reserve_counter_batch_bva(
    #[case] current: Option<(u32, u32)>,
    #[case] count: u32,
    #[case] expected: Result<(u32, u32), Error>,
) {
    assert_eq!(reserve_counter_batch(current, count), expected);
}

// ============================================================================
// 5. Recovery Key Encoding/Decoding BVA
// ============================================================================

#[test]
fn recovery_key_round_trip_and_length_checksum_boundaries() {
    let key = RecoveryKey::generate().unwrap();
    let text = key.to_text();
    let stripped: String = text.chars().filter(|&c| c != '-').collect();
    assert_eq!(stripped.len(), 56);

    // Valid canonical and relaxed forms round-trip identically.
    assert_eq!(RecoveryKey::from_text(&text).unwrap().to_text(), text);
    assert_eq!(
        RecoveryKey::from_text(&stripped.to_lowercase())
            .unwrap()
            .to_text(),
        text
    );

    // Length boundaries: 55 (len - 1) and 57 (len + 1) rejected with InvalidLength.
    assert_eq!(
        RecoveryKey::from_text(&stripped[..55]).err(),
        Some(Error::InvalidLength)
    );
    assert_eq!(
        RecoveryKey::from_text(&format!("{stripped}0")).err(),
        Some(Error::InvalidLength)
    );

    // Invalid Crockford alphabet character ('U') rejected with InvalidValue.
    let mut bad_char: Vec<char> = stripped.chars().collect();
    bad_char[0] = 'U';
    assert_eq!(
        RecoveryKey::from_text(&bad_char.into_iter().collect::<String>()).err(),
        Some(Error::InvalidValue)
    );

    // Single-symbol checksum corruption rejected with InvalidValue.
    let mut bad_check: Vec<char> = stripped.chars().collect();
    bad_check[55] = if bad_check[55] == '0' { '1' } else { '0' };
    assert_eq!(
        RecoveryKey::from_text(&bad_check.into_iter().collect::<String>()).err(),
        Some(Error::InvalidValue)
    );
}

#[rstest]
#[case::padding_0x10(0x10)]
#[case::padding_0x20(0x20)]
#[case::padding_0x40(0x40)]
#[case::padding_0x80(0x80)]
#[case::padding_0xf0(0xf0)]
fn recovery_key_rejects_non_zero_padding_bits(#[case] high_nibble: u8) {
    let mut payload = [0u8; 35];
    payload[32] = high_nibble | 0x05;
    let mut vals = [0u8; 56];
    for (i, v) in vals.iter_mut().enumerate() {
        *v = pack_recovery_five_bits(&payload, i);
    }
    assert_eq!(unpack_recovery_280(&vals), Err(Error::InvalidValue));
}

#[rstest]
#[case::max_valid_symbol_31(31, true)]
#[case::first_invalid_symbol_32(32, false)]
#[case::max_u8_symbol_255(255, false)]
fn recovery_key_symbol_value_boundary(#[case] symbol: u8, #[case] valid: bool) {
    let mut vals = [0u8; 56];
    vals[0] = symbol;
    assert_eq!(unpack_recovery_280(&vals).is_ok(), valid);
}

// ============================================================================
// 6. Authorization Decision Table: Role × Device × Workspace Epoch
// ============================================================================

fn clone_signing_key(key: &signature::SigningKey) -> signature::SigningKey {
    signature::SigningKey::from_seed(key.suite(), key.seed().as_slice()).unwrap()
}

fn dummy_metadata_v1(sender_certificate: Hash) -> EncryptedMetadata {
    EncryptedMetadata {
        epoch: 0,
        ciphertext: AeadCiphertext {
            suite: ContentSuite::Aes256Gcm,
            sender_certificate,
            generation: 0,
            nonce: vec![0; 12],
            ciphertext: vec![0; 16],
        },
    }
}

fn dummy_metadata_v2(sender_certificate: Hash) -> EncryptedMetadataV2 {
    EncryptedMetadataV2 {
        workspace_key_id: Hash([2u8; 48]),
        ciphertext: AeadCiphertext {
            suite: ContentSuite::Aes256Gcm,
            sender_certificate,
            generation: 0,
            nonce: vec![0; 12],
            ciphertext: vec![0; 16],
        },
    }
}

struct Actor {
    account: Id,
    identity: signature::SigningKey,
    certification: signature::SigningKey,
    records: Vec<AccountRecord>,
}

struct ActorDevice {
    key: signature::SigningKey,
    cert: Hash,
    device_id: Id,
}

impl Actor {
    fn new() -> Self {
        let mut actor = Self {
            account: Id::random().unwrap(),
            identity: signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap(),
            certification: signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap(),
            records: Vec::new(),
        };
        let body = AccountRecordBody::Authority(AuthorityRecord {
            generation: 0,
            identity_key: SignaturePublicKey(actor.identity.verifying_key()),
            certification_key: SignaturePublicKey(actor.certification.verifying_key()),
        });
        let id_key = clone_signing_key(&actor.identity);
        actor.push(&id_key, sig_label::AUTHORITY_RECORD, body);
        actor
    }

    fn fingerprint(&self) -> Hash {
        account_fingerprint(&SignaturePublicKey(self.identity.verifying_key()))
    }

    fn push(
        &mut self,
        key: &signature::SigningKey,
        label: SignatureLabel,
        body: AccountRecordBody,
    ) -> Hash {
        let (sequence, previous) = match self.records.last() {
            None => (0, Hash::ZERO),
            Some(last) => (last.tbs.sequence + 1, account_record_hash(last)),
        };
        let rec = signed(
            key,
            label,
            AccountRecordContent {
                account: self.account,
                sequence,
                previous,
                created: 0,
                body,
            },
        )
        .unwrap();
        let hash = account_record_hash(&rec);
        self.records.push(rec);
        hash
    }

    fn add_device(&mut self, kind: DeviceKind) -> ActorDevice {
        let key = signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap();
        let kem_pub = KemPublicKey(
            kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm)
                .unwrap()
                .encapsulation_key(),
        );
        let device_id = Id::random().unwrap();
        let cert_key = clone_signing_key(&self.certification);
        let cert = self.push(
            &cert_key,
            sig_label::DEVICE_CERTIFICATE,
            AccountRecordBody::DeviceCertificate(DeviceCertificate {
                device: device_id,
                signing_key: SignaturePublicKey(key.verifying_key()),
                encryption_key: kem_pub,
                kind,
                name: Vec::new(),
            }),
        );
        ActorDevice {
            key,
            cert,
            device_id,
        }
    }

    fn revoke_device(&mut self, dev: &ActorDevice) {
        self.certification = signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap();
        let next_gen = self
            .records
            .iter()
            .filter_map(|r| match &r.tbs.body {
                AccountRecordBody::Authority(a) => Some(a.generation),
                _ => None,
            })
            .max()
            .unwrap()
            + 1;
        let id_key = clone_signing_key(&self.identity);
        self.push(
            &id_key,
            sig_label::AUTHORITY_RECORD,
            AccountRecordBody::Authority(AuthorityRecord {
                generation: next_gen,
                identity_key: SignaturePublicKey(self.identity.verifying_key()),
                certification_key: SignaturePublicKey(self.certification.verifying_key()),
            }),
        );
        let cert_key = clone_signing_key(&self.certification);
        self.push(
            &cert_key,
            sig_label::DEVICE_REVOCATION,
            AccountRecordBody::DeviceRevocation(DeviceRevocation {
                device: dev.device_id,
                certificate: dev.cert,
            }),
        );
    }

    fn log(&self) -> AccountLog {
        AccountLog::verify(&self.records).unwrap()
    }
}

#[derive(Clone, Copy, Debug)]
enum RoleKind {
    Owner,
    Admin,
    Editor,
    Commenter,
    Reader,
    Removed,
}

#[derive(Clone, Copy, Debug)]
enum DeviceMode {
    Full,
    RestrictedInScope,
    RestrictedOutOfScope,
    Revoked,
}

#[derive(Clone, Copy, Debug)]
enum EpochMode {
    V1Legacy,
    V2Active,
    KeyRotated,
}

/// Decision Table verifying `Role × Device × Workspace Epoch` for a signed
/// `ManageWorkspace` (`ChangeSettings`) operation and effective edit rights.
#[rstest]
#[case::owner_full_v1(RoleKind::Owner, DeviceMode::Full, EpochMode::V1Legacy, true, true)]
#[case::owner_full_v2(RoleKind::Owner, DeviceMode::Full, EpochMode::V2Active, true, true)]
#[case::owner_full_rotated(RoleKind::Owner, DeviceMode::Full, EpochMode::KeyRotated, true, true)]
#[case::owner_restricted_in_scope(
    RoleKind::Owner,
    DeviceMode::RestrictedInScope,
    EpochMode::V2Active,
    false,
    true
)]
#[case::owner_restricted_out_of_scope(
    RoleKind::Owner,
    DeviceMode::RestrictedOutOfScope,
    EpochMode::V2Active,
    false,
    false
)]
#[case::owner_revoked(
    RoleKind::Owner,
    DeviceMode::Revoked,
    EpochMode::V2Active,
    false,
    false
)]
#[case::admin_full_v2(RoleKind::Admin, DeviceMode::Full, EpochMode::V2Active, true, true)]
#[case::admin_restricted_in_scope(
    RoleKind::Admin,
    DeviceMode::RestrictedInScope,
    EpochMode::V2Active,
    false,
    true
)]
#[case::admin_revoked(
    RoleKind::Admin,
    DeviceMode::Revoked,
    EpochMode::V2Active,
    false,
    false
)]
#[case::editor_full_v2(RoleKind::Editor, DeviceMode::Full, EpochMode::V2Active, false, true)]
#[case::editor_restricted_in_scope(
    RoleKind::Editor,
    DeviceMode::RestrictedInScope,
    EpochMode::V2Active,
    false,
    true
)]
#[case::commenter_full_v2(
    RoleKind::Commenter,
    DeviceMode::Full,
    EpochMode::V2Active,
    false,
    false
)]
#[case::reader_full_v2(RoleKind::Reader, DeviceMode::Full, EpochMode::V2Active, false, false)]
#[case::removed_full_v2(RoleKind::Removed, DeviceMode::Full, EpochMode::V2Active, false, false)]
fn authorization_decision_table_role_device_epoch(
    #[case] role: RoleKind,
    #[case] device_mode: DeviceMode,
    #[case] epoch_mode: EpochMode,
    #[case] expect_manage_workspace_allowed: bool,
    #[case] expect_can_edit: bool,
) {
    let workspace = Id::random().unwrap();
    let other_ws = Id::random().unwrap();

    let mut owner = Actor::new();
    let owner_full = owner.add_device(DeviceKind::Full);

    let owner_salt = [0u8; 16];
    let admin_salt = [1u8; 16];
    let editor_salt = [2u8; 16];
    let commenter_salt = [3u8; 16];
    let reader_salt = [4u8; 16];
    let owner_role_id = refmd_protocol::federation::derive_role_id(
        workspace,
        owner.account,
        owner_full.cert,
        owner_salt,
    );
    let admin_role_id = refmd_protocol::federation::derive_role_id(
        workspace,
        owner.account,
        owner_full.cert,
        admin_salt,
    );
    let editor_role_id = refmd_protocol::federation::derive_role_id(
        workspace,
        owner.account,
        owner_full.cert,
        editor_salt,
    );
    let commenter_role_id = refmd_protocol::federation::derive_role_id(
        workspace,
        owner.account,
        owner_full.cert,
        commenter_salt,
    );
    let reader_role_id = refmd_protocol::federation::derive_role_id(
        workspace,
        owner.account,
        owner_full.cert,
        reader_salt,
    );

    let mut member = Actor::new();
    let member_dev = match device_mode {
        DeviceMode::Full => member.add_device(DeviceKind::Full),
        DeviceMode::RestrictedInScope => {
            member.add_device(DeviceKind::Restricted(vec![ScopeEntry {
                workspace,
                resource: None,
                permissions: Permissions::of(&[Permission::Edit, Permission::Comment]),
            }]))
        }
        DeviceMode::RestrictedOutOfScope => {
            member.add_device(DeviceKind::Restricted(vec![ScopeEntry {
                workspace: other_ws,
                resource: None,
                permissions: Permissions::of(&[Permission::Edit]),
            }]))
        }
        DeviceMode::Revoked => {
            let d = member.add_device(DeviceKind::Full);
            member.revoke_device(&d);
            d
        }
    };

    let owner_actor_dev = match (role, device_mode) {
        (RoleKind::Owner, DeviceMode::RestrictedInScope) => {
            owner.add_device(DeviceKind::Restricted(vec![ScopeEntry {
                workspace,
                resource: None,
                permissions: Permissions::of(&[Permission::Edit, Permission::Comment]),
            }]))
        }
        (RoleKind::Owner, DeviceMode::RestrictedOutOfScope) => {
            owner.add_device(DeviceKind::Restricted(vec![ScopeEntry {
                workspace: other_ws,
                resource: None,
                permissions: Permissions::of(&[Permission::Edit]),
            }]))
        }
        (RoleKind::Owner, DeviceMode::Revoked) => {
            let d = owner.add_device(DeviceKind::Full);
            owner.revoke_device(&d);
            d
        }
        _ => ActorDevice {
            key: clone_signing_key(&owner_full.key),
            cert: owner_full.cert,
            device_id: owner_full.device_id,
        },
    };

    if matches!(epoch_mode, EpochMode::V1Legacy) {
        let mut logs = BTreeMap::new();
        logs.insert(owner.account, owner.log());
        let roles_v1 = vec![
            RoleDefinition {
                role: owner_role_id,
                permissions: Permissions::ALL,
                name: dummy_metadata_v1(owner_full.cert),
            },
            RoleDefinition {
                role: admin_role_id,
                permissions: Permissions::of(&[
                    Permission::Edit,
                    Permission::ManageWorkspace,
                    Permission::ManageMembers,
                ]),
                name: dummy_metadata_v1(owner_full.cert),
            },
            RoleDefinition {
                role: editor_role_id,
                permissions: Permissions::of(&[Permission::Edit, Permission::Comment]),
                name: dummy_metadata_v1(owner_full.cert),
            },
        ];
        let settings_v1 = WorkspaceSettings {
            trash_retention_days: 30,
            history_retention_days: 365,
            private_settings: dummy_metadata_v1(owner_full.cert),
        };
        let create = signed(
            &owner_full.key,
            sig_label::AUTHORIZATION_ENTRY,
            AuthorizationEntryContent {
                workspace,
                sequence: 0,
                previous: Hash::ZERO,
                author_account: owner.account,
                author_certificate: owner_full.cert,
                author_account_sequence: owner.log().sequence(),
                created: 1,
                operation: Operation::CreateWorkspace(CreateWorkspace {
                    owner_fingerprint: owner.fingerprint(),
                    roles: roles_v1,
                    settings: settings_v1,
                    key_check: Hash([1u8; 48]),
                }),
            },
        )
        .unwrap();
        let mut auth_log = AuthorizationLog::create(&create, &logs).unwrap();
        let update = signed(
            &owner_actor_dev.key,
            sig_label::AUTHORIZATION_ENTRY,
            AuthorizationEntryContent {
                workspace,
                sequence: 1,
                previous: refmd_protocol::authorization::authorization_entry_hash(&create),
                author_account: owner.account,
                author_certificate: owner_actor_dev.cert,
                author_account_sequence: owner.log().sequence(),
                created: 2,
                operation: Operation::ChangeSettings(WorkspaceSettings {
                    trash_retention_days: 30,
                    history_retention_days: 365,
                    private_settings: dummy_metadata_v1(owner_actor_dev.cert),
                }),
            },
        )
        .unwrap();
        assert_eq!(
            auth_log.apply(&update, &logs).is_ok(),
            expect_manage_workspace_allowed
        );
        assert_eq!(
            evaluate_v2_write_mode(V2WriteModeInput {
                has_active_v2_key: false,
                is_v2: false,
                server_dag_v2: false,
                is_full_device: true,
                deleted: false,
                has_write_permission: true,
                has_pending_v1_auth: false,
            }),
            V2WriteMode::StayLegacyV1
        );
        return;
    }

    // V2Active and KeyRotated cases via FederatedWorkspaceView.
    let mut logs = BTreeMap::new();
    logs.insert(owner.account, owner.log());
    logs.insert(member.account, member.log());

    let roles_v2 = vec![
        RoleDefinitionV2 {
            role: owner_role_id,
            salt: owner_salt,
            permissions: Permissions::ALL,
            name: dummy_metadata_v2(owner_full.cert),
        },
        RoleDefinitionV2 {
            role: admin_role_id,
            salt: admin_salt,
            permissions: Permissions::of(&[
                Permission::Edit,
                Permission::ManageWorkspace,
                Permission::ManageMembers,
            ]),
            name: dummy_metadata_v2(owner_full.cert),
        },
        RoleDefinitionV2 {
            role: editor_role_id,
            salt: editor_salt,
            permissions: Permissions::of(&[Permission::Edit, Permission::Comment]),
            name: dummy_metadata_v2(owner_full.cert),
        },
        RoleDefinitionV2 {
            role: commenter_role_id,
            salt: commenter_salt,
            permissions: Permissions::of(&[Permission::Comment]),
            name: dummy_metadata_v2(owner_full.cert),
        },
        RoleDefinitionV2 {
            role: reader_role_id,
            salt: reader_salt,
            permissions: Permissions::NONE,
            name: dummy_metadata_v2(owner_full.cert),
        },
    ];
    let settings_v2 = WorkspaceSettingsV2 {
        trash_retention_days: 30,
        history_retention_days: 365,
        private_settings: dummy_metadata_v2(owner_full.cert),
    };
    let create_v2 = signed(
        &owner_full.key,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace,
            parents: Vec::new(),
            auth_parents: Vec::new(),
            created: 1,
            author_account: owner.account,
            author_certificate: owner_full.cert,
            author_account_sequence: owner.log().sequence(),
            operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                owner_fingerprint: owner.fingerprint(),
                roles: roles_v2,
                settings: settings_v2.clone(),
                key_id: Hash([2u8; 48]),
            }),
        },
    )
    .unwrap();
    let mut view = FederatedWorkspaceView::create_v2(&create_v2, logs).unwrap();

    let target_role = match role {
        RoleKind::Owner => None,
        RoleKind::Admin => Some(admin_role_id),
        RoleKind::Editor | RoleKind::Removed => Some(editor_role_id),
        RoleKind::Commenter => Some(commenter_role_id),
        RoleKind::Reader => Some(reader_role_id),
    };
    if let Some(r_id) = target_role {
        let parents = view.dag().current_heads().heads;
        let add_entry = signed(
            &owner_full.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace,
                parents: parents.clone(),
                auth_parents: parents,
                created: 2,
                author_account: owner.account,
                author_certificate: owner_full.cert,
                author_account_sequence: owner.log().sequence(),
                operation: OperationV2::AddMember(AddMemberV2 {
                    account: member.account,
                    identity_fingerprint: member.fingerprint(),
                    role: r_id,
                    home_server: None,
                    address: None,
                }),
            },
        )
        .unwrap();
        view.apply(&Submission {
            objects: vec![AnyObject::AuthorizationEntryV2(add_entry).to_object()],
        })
        .unwrap();
    }
    if matches!(role, RoleKind::Removed) {
        let parents = view.dag().current_heads().heads;
        let remove_entry = signed(
            &owner_full.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace,
                parents: parents.clone(),
                auth_parents: parents,
                created: 3,
                author_account: owner.account,
                author_certificate: owner_full.cert,
                author_account_sequence: owner.log().sequence(),
                operation: OperationV2::RemoveMember(RemoveMember {
                    account: member.account,
                }),
            },
        )
        .unwrap();
        view.apply(&Submission {
            objects: vec![AnyObject::AuthorizationEntryV2(remove_entry).to_object()],
        })
        .unwrap();
    }

    if matches!(epoch_mode, EpochMode::KeyRotated) {
        assert!(can_use_workspace_key_v2(false, false));
        assert!(!can_use_workspace_key_v2(true, false));
        assert_eq!(
            evaluate_v2_write_mode(V2WriteModeInput {
                has_active_v2_key: false,
                is_v2: true,
                server_dag_v2: true,
                is_full_device: true,
                deleted: false,
                has_write_permission: true,
                has_pending_v1_auth: false,
            }),
            V2WriteMode::FailClosedNoV2Key
        );
    }

    let (actor_account, actor_dev, actor_seq) = match role {
        RoleKind::Owner => (owner.account, &owner_actor_dev, owner.log().sequence()),
        _ => (member.account, &member_dev, member.log().sequence()),
    };

    let device_kind = view
        .directory()
        .accounts
        .get(&actor_account)
        .and_then(|log| log.device(&actor_dev.device_id))
        .filter(|d| !d.revoked())
        .map(|d| d.certificate.kind.clone());
    let can_edit = device_kind.as_ref().is_some_and(|kind| {
        view.current_state()
            .effective_permissions(&actor_account, kind)
            .is_some_and(|p| p.contains(Permission::Edit))
    });
    assert_eq!(can_edit, expect_can_edit);

    let parents = view.dag().current_heads().heads;
    let update_entry = signed(
        &actor_dev.key,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace,
            parents: parents.clone(),
            auth_parents: parents,
            created: 10,
            author_account: actor_account,
            author_certificate: actor_dev.cert,
            author_account_sequence: actor_seq,
            operation: OperationV2::ChangeSettings(WorkspaceSettingsV2 {
                trash_retention_days: 30,
                history_retention_days: 365,
                private_settings: dummy_metadata_v2(actor_dev.cert),
            }),
        },
    )
    .unwrap();
    let admitted = view
        .apply(&Submission {
            objects: vec![AnyObject::AuthorizationEntryV2(update_entry).to_object()],
        })
        .is_ok();
    assert_eq!(admitted, expect_manage_workspace_allowed);
}
