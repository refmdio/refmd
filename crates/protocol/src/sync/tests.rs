//! Tests of sync objects and messages.

use std::collections::BTreeMap;

use super::*;
use crate::wire::{Error, Hash, Id, decode, encode};

fn snake_case(name: &str) -> String {
    let mut out = String::new();
    for (index, character) in name.chars().enumerate() {
        if character.is_uppercase() {
            if index > 0 {
                out.push('_');
            }
            out.extend(character.to_lowercase());
        } else {
            out.push(character);
        }
    }
    out
}

/// The `ObjectType` enumeration of the synchronization specification.
fn specified_types() -> BTreeMap<String, u16> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/sync.md");
    let document = std::fs::read_to_string(path).expect("synchronization specification");
    let start = document
        .find("enum {\n    /* account scope */")
        .expect("ObjectType");
    let block = &document[start..start + document[start..].find("} ObjectType;").unwrap()];
    let mut types = BTreeMap::new();
    for item in block.split([',', '\n']) {
        let item = item.trim();
        if let Some((name, rest)) = item.split_once('(')
            && let Ok(value) = rest.trim_end_matches(')').parse::<u16>()
        {
            types.insert(name.trim().to_owned(), value);
        }
    }
    types
}

fn debug_name(object_type: ObjectType) -> String {
    format!("{object_type:?}")
}

#[test]
fn object_types_match_the_specification() {
    let implemented: BTreeMap<String, u16> = ObjectType::ALL
        .iter()
        .map(|object_type| (snake_case(&debug_name(*object_type)), object_type.value()))
        .collect();
    assert_eq!(implemented, specified_types());
    for object_type in ObjectType::ALL {
        let expected = if object_type.value() < 16 {
            ScopeKind::Account
        } else {
            ScopeKind::Workspace
        };
        assert_eq!(object_type.scope(), expected);
    }
}

#[test]
fn messages_round_trip_and_reject_non_canonical_inputs() {
    let decline = crate::account::EnrollmentDeclineContent {
        account: Id([1; 16]),
        request: Hash([2; 48]),
        existing_certificate: Hash([3; 48]),
    }
    .sign(&crate::testing::signing_key())
    .unwrap();
    let object = AnyObject::EnrollmentDecline(decline.clone()).to_object();
    assert_eq!(object.object_type, ObjectType::EnrollmentDecline);
    assert_eq!(
        object.parse().unwrap(),
        AnyObject::EnrollmentDecline(decline)
    );

    let batch = ObjectBatch {
        objects: vec![StoredObject {
            position: 7,
            stored: 1_700_000_000_000,
            object: object.clone(),
        }],
        caught_up: true,
    };
    assert_eq!(decode::<ObjectBatch>(&encode(&batch)).unwrap(), batch);
    let submission = Submission {
        objects: vec![object.clone(), object.clone()],
    };
    assert_eq!(
        decode::<Submission>(&encode(&submission)).unwrap(),
        submission
    );
    assert_eq!(
        decode::<Submission>(&[0, 0, 0, 0]),
        Err(Error::InvalidLength),
        "a submission has an object"
    );

    let mut flagged = encode(&batch);
    *flagged.last_mut().unwrap() = 2;
    assert_eq!(
        decode::<ObjectBatch>(&flagged),
        Err(Error::InvalidPresence(2))
    );
    let mut unknown = encode(&object);
    unknown[1] = 99;
    assert_eq!(
        decode::<Object>(&unknown),
        Err(Error::InvalidEnumeration(99))
    );
    let wrong = Object {
        object_type: ObjectType::UpdateBatch,
        bytes: object.bytes,
    };
    assert!(wrong.parse().is_err());

    let request = AccountRecordsRequest {
        account: Id([4; 16]),
        from: 9,
    };
    assert_eq!(
        decode::<AccountRecordsRequest>(&encode(&request)).unwrap(),
        request
    );
    let resource = ResourceRequest {
        resource: Id([5; 16]),
    };
    assert_eq!(
        decode::<ResourceRequest>(&encode(&resource)).unwrap(),
        resource
    );
    let page = ResourceObjectsRequest {
        resource: Id([3; 16]),
        after: 3,
    };
    assert_eq!(
        decode::<ResourceObjectsRequest>(&encode(&page)).unwrap(),
        page
    );
}

mod view {
    use super::*;
    use crate::authorization::*;
    use crate::content::{ContentHeader, seal_update_batch};
    use crate::keys::{
        NewResourceKey, NewResourceKeys, WorkspaceKeyContext, deliver_workspace_key,
    };
    use crate::testing::*;
    use crate::wire::Signer;

    fn object(value: AnyObject) -> Object {
        value.to_object()
    }

    fn signer(account: &TestAccount, device: &TestDevice, log: &AuthorizationLog) -> Signer {
        Signer {
            certificate: device.certificate,
            account_sequence: account.sequence(),
            authorization: log.current_ref(),
        }
    }

    struct Fixture {
        owner: (TestAccount, TestDevice),
        workspace: Workspace,
        log: AuthorizationLog,
        view: WorkspaceView,
    }

    fn fixture() -> Fixture {
        let owner = person();
        let (workspace, log) = Workspace::create(&owner.0, &owner.1);
        let view =
            WorkspaceView::create(&workspace.entries[0], workspace.accounts.clone()).unwrap();
        Fixture {
            owner,
            workspace,
            log,
            view,
        }
    }

    fn add(fixture: &mut Fixture, member: &TestAccount, role: Id) -> AuthorizationEntry {
        fixture.workspace.know(member);
        fixture.view.update_account(member.log());
        let entry = fixture.workspace.entry(
            &fixture.owner.0,
            &fixture.owner.1,
            Operation::AddMember(AddMember {
                account: member.account,
                identity_fingerprint: member.fingerprint(),
                role,
                address: None,
            }),
        );
        fixture
            .workspace
            .apply(&mut fixture.log, entry.clone())
            .unwrap();
        entry
    }

    #[test]
    fn entries_and_deliveries_are_admitted_atomically() {
        let mut fixture = fixture();
        let editor = person();
        let role = fixture.workspace.editor;
        let entry = add(&mut fixture, &editor.0, role);
        let context = WorkspaceKeyContext {
            workspace: fixture.workspace.workspace,
            epoch: 0,
            recipient_account: editor.0.account,
            encryption_generation: 0,
        };
        let delivery = deliver_workspace_key(
            context,
            &[1; 32],
            &kem_public(),
            signer(&fixture.owner.0, &fixture.owner.1, &fixture.log),
            &fixture.owner.1.key,
        )
        .unwrap();
        let submission = Submission {
            objects: vec![
                object(AnyObject::AuthorizationEntry(entry.clone())),
                object(AnyObject::WorkspaceKeyDelivery(delivery.clone())),
            ],
        };

        let evaluated = fixture.view.evaluate(&submission).unwrap();
        assert_eq!(
            fixture.view.log().len(),
            1,
            "evaluation leaves the view unchanged"
        );
        assert_eq!(
            evaluated[1].summary.recipient_account,
            Some(editor.0.account)
        );

        // A delivery to a stranger rejects the whole submission.
        let stranger = WorkspaceKeyContext {
            recipient_account: Id([9; 16]),
            ..context
        };
        let bad = deliver_workspace_key(
            stranger,
            &[1; 32],
            &kem_public(),
            signer(&fixture.owner.0, &fixture.owner.1, &fixture.log),
            &fixture.owner.1.key,
        )
        .unwrap();
        let rejected = Submission {
            objects: vec![
                submission.objects[0].clone(),
                object(AnyObject::WorkspaceKeyDelivery(bad)),
            ],
        };
        assert_eq!(
            fixture.view.apply(&rejected),
            Err((1, Rejection::Forbidden))
        );
        assert_eq!(fixture.view.log().len(), 1);

        fixture.view.apply(&submission).unwrap();
        assert_eq!(fixture.view.log().len(), 2);
        // The same entry again no longer follows the last entry.
        let again = Submission {
            objects: vec![submission.objects[0].clone()],
        };
        assert_eq!(
            fixture.view.apply(&again),
            Err((0, Rejection::Conflict { sequence: 1 }))
        );
    }

    #[test]
    fn content_needs_keys_permission_and_unique_sequence_numbers() {
        let mut fixture = fixture();
        let editor = person();
        let viewer = person();
        let (editor_role, viewer_role) = (fixture.workspace.editor, fixture.workspace.viewer);
        for (member, role) in [(&editor.0, editor_role), (&viewer.0, viewer_role)] {
            let entry = add(&mut fixture, member, role);
            fixture
                .view
                .apply(&Submission {
                    objects: vec![object(AnyObject::AuthorizationEntry(entry))],
                })
                .unwrap();
        }
        let resource = Id::random().unwrap();
        let key = [5u8; 32];
        let header = |account: &TestAccount, device: &TestDevice, sequence| ContentHeader {
            workspace: fixture.workspace.workspace,
            resource,
            key_version: 0,
            signer: signer(account, device, &fixture.log),
            sequence,
        };
        let batch = |header: ContentHeader, device: &TestDevice, text: &[u8]| {
            object(AnyObject::UpdateBatch(
                seal_update_batch(header, &key, text, 0, &device.key).unwrap(),
            ))
        };
        let first = batch(header(&editor.0, &editor.1, 0), &editor.1, b"one");
        assert_eq!(
            fixture.view.apply(&Submission {
                objects: vec![first.clone()]
            }),
            Err((0, Rejection::Pending))
        );

        let keys = NewResourceKeys {
            workspace: fixture.workspace.workspace,
            epoch: 0,
            workspace_key: &[1; 32],
            signer: signer(&editor.0, &editor.1, &fixture.log),
            keys: vec![NewResourceKey {
                resource,
                version: 0,
                key: &key,
                previous: None,
            }],
            wrap_generation: 0,
            chain_generation: 0,
        }
        .sign(&editor.1.key)
        .unwrap();
        let admitted = fixture
            .view
            .apply(&Submission {
                objects: vec![object(AnyObject::ResourceKeys(keys))],
            })
            .unwrap();
        assert_eq!(admitted[0].summary.resources, vec![resource]);
        assert_eq!(
            fixture
                .view
                .resource_keys(&resource)
                .unwrap()
                .versions
                .len(),
            1
        );

        let admitted = fixture
            .view
            .apply(&Submission {
                objects: vec![first.clone()],
            })
            .unwrap();
        assert!(!admitted[0].existing);
        assert_eq!(admitted[0].summary.header_sequence, Some(0));
        assert!(
            fixture
                .view
                .apply(&Submission {
                    objects: vec![first]
                })
                .unwrap()[0]
                .existing,
            "a resubmission is recognized"
        );
        let conflicting = batch(header(&editor.0, &editor.1, 0), &editor.1, b"other");
        assert_eq!(
            fixture.view.apply(&Submission {
                objects: vec![conflicting]
            }),
            Err((0, Rejection::Duplicate))
        );

        let from_viewer = batch(header(&viewer.0, &viewer.1, 0), &viewer.1, b"view");
        assert_eq!(
            fixture.view.apply(&Submission {
                objects: vec![from_viewer]
            }),
            Err((0, Rejection::Forbidden))
        );
        let account_object = AnyObject::EnrollmentDecline(
            crate::account::EnrollmentDeclineContent {
                account: Id([1; 16]),
                request: Hash([2; 48]),
                existing_certificate: Hash([3; 48]),
            }
            .sign(&fixture.owner.1.key)
            .unwrap(),
        );
        assert_eq!(
            fixture.view.apply(&Submission {
                objects: vec![object(account_object)]
            }),
            Err((0, Rejection::Invalid))
        );
    }

    #[test]
    fn guest_views_admit_excerpts_of_the_resources_they_receive() {
        let fixture = fixture();
        let (shared, other) = (Id::random().unwrap(), Id::random().unwrap());
        let keys = NewResourceKeys {
            workspace: fixture.workspace.workspace,
            epoch: 0,
            workspace_key: &[1; 32],
            signer: signer(&fixture.owner.0, &fixture.owner.1, &fixture.log),
            keys: [shared, other]
                .iter()
                .map(|resource| NewResourceKey {
                    resource: *resource,
                    version: 0,
                    key: &[5; 32],
                    previous: None,
                })
                .collect(),
            wrap_generation: 0,
            chain_generation: 0,
        }
        .sign(&fixture.owner.1.key)
        .unwrap();
        let index = keys
            .items
            .iter()
            .position(|item| item.resource == shared)
            .unwrap();
        let excerpt = Submission {
            objects: vec![object(AnyObject::ResourceKeyExcerpt(
                keys.excerpt(index).unwrap(),
            ))],
        };

        // The server's view admits only whole batches.
        let mut server = fixture.view.clone();
        assert_eq!(server.apply(&excerpt), Err((0, Rejection::Invalid)));

        let mut guest = fixture.view.clone().for_guest();
        let admitted = guest.apply(&excerpt).unwrap();
        assert_eq!(admitted[0].summary.resources, vec![shared]);
        assert_eq!(guest.resource_keys(&shared).unwrap().versions.len(), 1);
        assert!(guest.resource_keys(&other).is_none());

        // Content of the shared resource is admitted with the excerpt's key.
        let header = ContentHeader {
            workspace: fixture.workspace.workspace,
            resource: shared,
            key_version: 0,
            signer: signer(&fixture.owner.0, &fixture.owner.1, &fixture.log),
            sequence: 0,
        };
        let batch = seal_update_batch(header, &[5; 32], b"text", 0, &fixture.owner.1.key).unwrap();
        guest
            .apply(&Submission {
                objects: vec![object(AnyObject::UpdateBatch(batch))],
            })
            .unwrap();

        // An excerpt whose proof does not match its batch is refused.
        let mut forged = keys.excerpt(index).unwrap();
        forged.item.key_check = Hash([7; 48]);
        let mut fresh = fixture.view.clone().for_guest();
        assert!(
            fresh
                .apply(&Submission {
                    objects: vec![object(AnyObject::ResourceKeyExcerpt(forged))],
                })
                .is_err()
        );
    }
}

#[test]
fn server_requests_round_trip_and_reject_unknown_operations() {
    let key = crate::testing::signing_key();
    let content = ServerRequestContent {
        workspace: Id([1; 16]),
        resource: Id([2; 16]),
        operation: ServerOperation::Withdraw,
        created: 7,
        content: Hash::ZERO,
        signer: crate::wire::Signer {
            certificate: Hash([3; 48]),
            account_sequence: 4,
            authorization: crate::wire::AuthorizationRef {
                sequence: 5,
                entry: Hash([6; 48]),
            },
        },
    };
    let request = content.sign(&key).unwrap();
    let bytes = encode(&request);
    assert_eq!(decode::<ServerRequest>(&bytes).unwrap(), request);
    // The operation follows the two identifiers, as uint16.
    let mut unknown = bytes.clone();
    unknown[32..34].copy_from_slice(&9u16.to_be_bytes());
    assert!(decode::<ServerRequest>(&unknown).is_err());
    assert_ne!(server_request_hash(&request), Hash::ZERO);
    // Signing is hedged: the same content signed again has another
    // signature, and the same hash.
    let again = content.sign(&key).unwrap();
    assert_ne!(encode(&again), bytes);
    assert_eq!(server_request_hash(&again), server_request_hash(&request));
}

mod large {
    use std::time::Instant;

    use super::*;
    use crate::authorization::{AuthorizationLog, Operation};
    use crate::content::{ContentHeader, seal_update_batch};
    use crate::keys::{
        LinkId, LinkKeyInput, LinkSecrets, NewResourceKey, NewResourceKeys, wrap_link_keys,
    };
    use crate::testing::*;
    use crate::wire::{SignaturePublicKey, Signer};

    const RESOURCES: usize = 10_000;
    const LINKS: usize = 100;

    /// A batch of 10,000 items and 100 share links whose link keys cover 100
    /// resources each, admitted in both orders. Each link key record is
    /// verified once, and the batch header is stored once for all its items.
    #[test]
    fn large_batches_with_many_links_stay_bounded() {
        let owner = person();
        let (mut workspace, mut log) = Workspace::create(&owner.0, &owner.1);
        let signer = |log: &AuthorizationLog| Signer {
            certificate: owner.1.certificate,
            account_sequence: owner.0.sequence(),
            authorization: log.current_ref(),
        };
        let mut links = Vec::new();
        for _ in 0..LINKS {
            let link = Id::random().unwrap();
            let secrets = LinkSecrets::derive(
                &[4; 32],
                &LinkId {
                    workspace: workspace.workspace,
                    link,
                },
            )
            .unwrap();
            let mut create = crate::testing::link(crate::authorization::ShareLevel::View);
            create.link = link;
            create.expires = None;
            create.grant_key = SignaturePublicKey(secrets.grant_key.verifying_key());
            let entry = workspace.entry(&owner.0, &owner.1, Operation::CreateShareLink(create));
            workspace.apply(&mut log, entry).unwrap();
            links.push((link, secrets));
        }
        let key = [5u8; 32];
        let resources: Vec<Id> = (0..RESOURCES).map(|_| Id::random().unwrap()).collect();
        let keys = NewResourceKeys {
            workspace: workspace.workspace,
            epoch: 0,
            workspace_key: &[1; 32],
            signer: signer(&log),
            keys: resources
                .iter()
                .map(|resource| NewResourceKey {
                    resource: *resource,
                    version: 0,
                    key: &key,
                    previous: None,
                })
                .collect(),
            wrap_generation: 0,
            chain_generation: 0,
        }
        .sign(&owner.1.key)
        .unwrap();
        let link_keys: Vec<Object> = links
            .iter()
            .enumerate()
            .map(|(index, (link, secrets))| {
                let input: Vec<LinkKeyInput<'_>> = resources[index * 100..(index + 1) * 100]
                    .iter()
                    .map(|resource| LinkKeyInput {
                        resource: *resource,
                        version: 0,
                        key: &key,
                    })
                    .collect();
                let record = wrap_link_keys(
                    workspace.workspace,
                    *link,
                    &input,
                    &secrets.wrapping_key,
                    signer(&log),
                    0,
                    &owner.1.key,
                )
                .unwrap();
                AnyObject::LinkKeys(record).to_object()
            })
            .collect();
        let entries: Vec<Object> = workspace
            .entries
            .iter()
            .skip(1)
            .map(|entry| AnyObject::AuthorizationEntry(entry.clone()).to_object())
            .collect();
        let batch = Submission {
            objects: vec![AnyObject::ResourceKeys(keys).to_object()],
        };
        let link_submission = Submission { objects: link_keys };

        for links_first in [false, true] {
            let mut view = WorkspaceView::create(&workspace.entries[0], workspace.accounts.clone())
                .unwrap()
                .without_sequence_tracking();
            view.apply(&Submission {
                objects: entries.clone(),
            })
            .unwrap();
            let started = Instant::now();
            if links_first {
                view.apply(&link_submission).unwrap();
                view.apply(&batch).unwrap();
            } else {
                view.apply(&batch).unwrap();
                view.apply(&link_submission).unwrap();
            }
            let elapsed = started.elapsed();
            eprintln!(
                "10,000 items and {LINKS} link key records, links first: {links_first}: {elapsed:?}"
            );
            assert!(elapsed.as_secs() < 60, "admission took {elapsed:?}");
            let last = resources[RESOURCES - 1];
            let versions = view.resource_keys(&last).unwrap();
            assert!(versions.is_wrapped_for(links[LINKS - 1].0, 0));
            let headers = view.batch_header_count();
            assert_eq!(headers, 1, "one stored header for 10,000 items");

            // Content of one resource needs no state change.
            let header = ContentHeader {
                workspace: workspace.workspace,
                resource: last,
                key_version: 0,
                signer: signer(&log),
                sequence: 0,
            };
            let content = Submission {
                objects: vec![
                    AnyObject::UpdateBatch(
                        seal_update_batch(header, &key, b"text", 0, &owner.1.key).unwrap(),
                    )
                    .to_object(),
                ],
            };
            assert!(!content.changes_view());
            assert!(batch.changes_view() && link_submission.changes_view());
            let before = format!("{view:?}");
            view.apply(&content).unwrap();
            assert_eq!(
                format!("{view:?}"),
                before,
                "content leaves the view unchanged"
            );
        }
    }
}

mod account {
    use zeroize::Zeroizing;

    use super::*;
    use crate::account::*;
    use crate::suite::{KemSuite, kem};
    use crate::testing::*;
    use crate::wire::KemPublicKey;
    use crate::wire::label::signature as label;

    fn records(account: &TestAccount) -> Submission {
        Submission {
            objects: account
                .records
                .iter()
                .map(|record| AnyObject::AccountRecord(record.clone()).to_object())
                .collect(),
        }
    }

    #[test]
    fn accounts_are_created_extended_and_receive_transfers() {
        let (mut account, _device) = person();
        let encryption =
            kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
        let recovery = RecoveryKey::generate().unwrap();
        let recovery_pair = recovery.key_pair(account.account).unwrap();
        let certification = account.certification.clone_key();
        account.push(
            &certification,
            label::ACCOUNT_ENCRYPTION_KEY,
            AccountRecordBody::AccountEncryptionKey(KeyRecord {
                generation: 0,
                key: KemPublicKey(encryption.encapsulation_key()),
            }),
        );
        account.push(
            &certification,
            label::RECOVERY_KEY,
            AccountRecordBody::RecoveryKey(KeyRecord {
                generation: 0,
                key: KemPublicKey(recovery_pair.encapsulation_key()),
            }),
        );

        let mut view = AccountView::new(account.account);
        let mut creation = records(&account);
        let secrets = AccountSecrets {
            authority_generation: 0,
            certification_seed: Zeroizing::new(
                account.certification.seed().as_slice().try_into().unwrap(),
            ),
            encryption_generation: 0,
            encryption_seed: Zeroizing::new(*encryption.seed()),
        };
        let backup = RecoveryBackupContent {
            identity_seed: Zeroizing::new(account.identity.seed().as_slice().try_into().unwrap()),
            secrets: secrets.clone(),
        }
        .seal(
            RecoveryBackupContext {
                account: account.account,
                recovery_generation: 0,
                backup_sequence: 1,
            },
            &recovery_pair.encapsulation_key(),
        )
        .unwrap();
        creation
            .objects
            .push(AnyObject::RecoveryBackup(backup.clone()).to_object());
        view.apply(&creation).unwrap();
        assert_eq!(view.log().unwrap().sequence(), 3);

        // A backup must replace a newer one; a stale record conflicts.
        let again = Submission {
            objects: vec![AnyObject::RecoveryBackup(backup).to_object()],
        };
        assert_eq!(
            view.apply(&again),
            Err((0, Rejection::Conflict { sequence: 1 }))
        );
        let first = Submission {
            objects: vec![creation.objects[0].clone()],
        };
        assert_eq!(
            view.apply(&first),
            Err((0, Rejection::Conflict { sequence: 3 }))
        );

        // A new device: its certificate and the transfer in one submission.
        let new_device = account.device(DeviceKind::Full);
        let new_encryption =
            kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
        let transfer = AccountSecretsTransfer {
            context: AccountSecretsContext {
                account: account.account,
                device: new_device.device,
                authority_generation: 0,
                encryption_generation: 0,
            },
            sealed: secrets
                .seal(
                    account.account,
                    new_device.device,
                    &new_encryption.encapsulation_key(),
                )
                .unwrap(),
        };
        let early = Submission {
            objects: vec![AnyObject::AccountSecrets(transfer.clone()).to_object()],
        };
        assert_eq!(
            view.apply(&early),
            Err((0, Rejection::Invalid)),
            "the device is not certified yet"
        );
        let enrollment = Submission {
            objects: vec![
                AnyObject::AccountRecord(account.records.last().unwrap().clone()).to_object(),
                AnyObject::AccountSecrets(transfer).to_object(),
            ],
        };
        view.apply(&enrollment).unwrap();
        assert!(view.log().unwrap().device(&new_device.device).is_some());

        let other = Submission {
            objects: vec![
                AnyObject::EnrollmentDecline(
                    crate::account::EnrollmentDeclineContent {
                        account: Id([7; 16]),
                        request: Hash([2; 48]),
                        existing_certificate: Hash([3; 48]),
                    }
                    .sign(&crate::testing::signing_key())
                    .unwrap(),
                )
                .to_object(),
            ],
        };
        assert_eq!(view.apply(&other), Err((0, Rejection::Invalid)));
    }
}

/// Writes the scenario that the server's tests replay, when
/// `REFMD_SCENARIO` names the output file:
///
/// ```text
/// REFMD_SCENARIO=test/fixtures/sync_scenario.json \
///   cargo test -p refmd-protocol -- --ignored write_server_scenario
/// ```
mod scenario {
    use base64ct::{Base64, Encoding};
    use zeroize::Zeroizing;

    use super::*;
    use crate::account::*;
    use crate::authorization::*;
    use crate::content::{ContentHeader, seal_update_batch};
    use crate::keys::{
        GuestCertificateContent, LinkId, LinkKeyInput, LinkSecrets, NewResourceKey,
        NewResourceKeys, WorkspaceKeyContext, deliver_workspace_key, wrap_link_keys,
    };
    use crate::suite::{KemSuite, kem};
    use crate::sync::{ServerOperation, ServerRequestContent, publication_hash};
    use crate::testing::*;
    use crate::wire::label::signature as label;
    use crate::wire::{KemPublicKey, SignaturePublicKey, Signer};

    fn b64(bytes: &[u8]) -> String {
        Base64::encode_string(bytes)
    }

    /// Completes an account with its encryption key, recovery key, and
    /// backup, and returns its creation submission.
    fn create_account(account: &mut TestAccount) -> (Submission, kem::DecapsulationKey) {
        let encryption =
            kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
        let recovery = RecoveryKey::generate()
            .unwrap()
            .key_pair(account.account)
            .unwrap();
        let certification = account.certification.clone_key();
        account.push(
            &certification,
            label::ACCOUNT_ENCRYPTION_KEY,
            AccountRecordBody::AccountEncryptionKey(KeyRecord {
                generation: 0,
                key: KemPublicKey(encryption.encapsulation_key()),
            }),
        );
        account.push(
            &certification,
            label::RECOVERY_KEY,
            AccountRecordBody::RecoveryKey(KeyRecord {
                generation: 0,
                key: KemPublicKey(recovery.encapsulation_key()),
            }),
        );
        let secrets = AccountSecrets {
            authority_generation: 0,
            certification_seed: Zeroizing::new(
                account.certification.seed().as_slice().try_into().unwrap(),
            ),
            encryption_generation: 0,
            encryption_seed: Zeroizing::new(*encryption.seed()),
        };
        let backup = RecoveryBackupContent {
            identity_seed: Zeroizing::new(account.identity.seed().as_slice().try_into().unwrap()),
            secrets,
        }
        .seal(
            RecoveryBackupContext {
                account: account.account,
                recovery_generation: 0,
                backup_sequence: 1,
            },
            &recovery.encapsulation_key(),
        )
        .unwrap();
        let mut objects: Vec<Object> = account
            .records
            .iter()
            .map(|record| AnyObject::AccountRecord(record.clone()).to_object())
            .collect();
        objects.push(AnyObject::RecoveryBackup(backup).to_object());
        (Submission { objects }, encryption)
    }

    fn step(scope: &str, id: Id, objects: Vec<Object>, expect: &str) -> serde_json::Value {
        serde_json::json!({
            "scope": scope,
            "id": b64(&id.0),
            "submission": b64(&encode(&Submission { objects })),
            "expect": expect,
        })
    }

    #[test]
    #[ignore = "writes a fixture file"]
    fn write_server_scenario() {
        let Ok(path) = std::env::var("REFMD_SCENARIO") else {
            return;
        };
        let mut owner = person();
        let mut member = person();
        let (owner_creation, _) = create_account(&mut owner.0);
        let (member_creation, member_encryption) = create_account(&mut member.0);
        let (mut workspace, mut log) = Workspace::create(&owner.0, &owner.1);
        // The creation entry was signed before the key records; it refers to
        // the account log state of the device certificate, which stays valid.
        let mut steps = vec![
            step("account", owner.0.account, owner_creation.objects, "ok"),
            step("account", member.0.account, member_creation.objects, "ok"),
            step(
                "workspace",
                workspace.workspace,
                vec![AnyObject::AuthorizationEntry(workspace.entries[0].clone()).to_object()],
                "ok",
            ),
        ];
        workspace.know(&member.0);
        let signer = |account: &TestAccount, device: &TestDevice, log: &AuthorizationLog| Signer {
            certificate: device.certificate,
            account_sequence: account.sequence(),
            authorization: log.current_ref(),
        };
        let role = workspace.editor;
        let add = workspace.entry(
            &owner.0,
            &owner.1,
            Operation::AddMember(AddMember {
                account: member.0.account,
                identity_fingerprint: member.0.fingerprint(),
                role,
                address: None,
            }),
        );
        workspace.apply(&mut log, add.clone()).unwrap();
        let context = WorkspaceKeyContext {
            workspace: workspace.workspace,
            epoch: 0,
            recipient_account: member.0.account,
            encryption_generation: 0,
        };
        let delivery = deliver_workspace_key(
            context,
            &[1; 32],
            &KemPublicKey(member_encryption.encapsulation_key()),
            signer(&owner.0, &owner.1, &log),
            &owner.1.key,
        )
        .unwrap();
        steps.push(step(
            "workspace",
            workspace.workspace,
            vec![
                AnyObject::AuthorizationEntry(add.clone()).to_object(),
                AnyObject::WorkspaceKeyDelivery(delivery).to_object(),
            ],
            "ok",
        ));

        let resource = Id::random().unwrap();
        let key = [5u8; 32];
        let keys = NewResourceKeys {
            workspace: workspace.workspace,
            epoch: 0,
            workspace_key: &[1; 32],
            signer: signer(&member.0, &member.1, &log),
            keys: vec![NewResourceKey {
                resource,
                version: 0,
                key: &key,
                previous: None,
            }],
            wrap_generation: 0,
            chain_generation: 0,
        }
        .sign(&member.1.key)
        .unwrap();
        steps.push(step(
            "workspace",
            workspace.workspace,
            vec![AnyObject::ResourceKeys(keys).to_object()],
            "ok",
        ));
        let header = ContentHeader {
            workspace: workspace.workspace,
            resource,
            key_version: 0,
            signer: signer(&member.0, &member.1, &log),
            sequence: 0,
        };
        let batch = AnyObject::UpdateBatch(
            seal_update_batch(header, &key, b"# Notes", 0, &member.1.key).unwrap(),
        )
        .to_object();
        steps.push(step(
            "workspace",
            workspace.workspace,
            vec![batch.clone()],
            "ok",
        ));
        steps.push(step(
            "workspace",
            workspace.workspace,
            vec![batch],
            "existing",
        ));
        // The entry again is a resubmission; another entry for the same
        // position conflicts.
        steps.push(step(
            "workspace",
            workspace.workspace,
            vec![AnyObject::AuthorizationEntry(add.clone()).to_object()],
            "existing",
        ));
        let mut stale = add.tbs.clone();
        stale.created += 1;
        let stale =
            crate::wire::ops::signed(&owner.1.key, label::AUTHORIZATION_ENTRY, stale).unwrap();
        steps.push(step(
            "workspace",
            workspace.workspace,
            vec![AnyObject::AuthorizationEntry(stale).to_object()],
            "conflict",
        ));

        // A snapshot by the member that covers its first batch.
        let snapshot_header = ContentHeader {
            workspace: workspace.workspace,
            resource,
            key_version: 0,
            signer: signer(&member.0, &member.1, &log),
            sequence: 2,
        };
        let covers = vec![crate::content::Coverage {
            sender_certificate: member.1.certificate,
            last_sequence: 0,
        }];
        let snapshot = crate::content::seal_snapshot(
            snapshot_header,
            covers,
            &key,
            b"# Notes",
            0,
            &member.1.key,
        )
        .unwrap();
        let snapshot = b64(&encode(&Submission {
            objects: vec![AnyObject::Snapshot(snapshot).to_object()],
        }));

        // An attachment of the document, uploaded as chunks before its
        // manifest is submitted.
        let attachment_header = ContentHeader {
            workspace: workspace.workspace,
            resource,
            key_version: 0,
            signer: signer(&member.0, &member.1, &log),
            sequence: 1,
        };
        let attachment_id = Id::random().unwrap();
        let sealed = crate::content::seal_attachment(
            attachment_header,
            attachment_id,
            &vec![9u8; 50_000],
            &key,
            0,
            &member.1.key,
        )
        .unwrap();
        let attachment = serde_json::json!({
            "id": b64(&attachment_id.0),
            "chunks": sealed.chunks.chunks.iter().map(|chunk| b64(&encode(chunk))).collect::<Vec<_>>(),
            "submission": b64(&encode(&Submission { objects: vec![AnyObject::AttachmentManifest(sealed.manifest).to_object()] })),
        });

        // A share link to the resource, with its link keys, and a guest
        // certificate issued under it.
        let link = Id::random().unwrap();
        let secrets = LinkSecrets::derive(
            &[7u8; 32],
            &LinkId {
                workspace: workspace.workspace,
                link,
            },
        )
        .unwrap();
        let create = workspace.entry(
            &owner.0,
            &owner.1,
            Operation::CreateShareLink(CreateShareLink {
                link,
                resource,
                level: ShareLevel::Edit,
                // In August 2028, after the server tests' fixed clock for
                // signed requests, so that tests can move past it.
                expires: Some(1_850_000_000_000),
                guest_limit: Some(1),
                grant_key: SignaturePublicKey(secrets.grant_key.verifying_key()),
                access_token: secrets.access_token_hash(),
                invitee_name: None,
            }),
        );
        workspace.apply(&mut log, create.clone()).unwrap();
        let input = [LinkKeyInput {
            resource,
            version: 0,
            key: &key,
        }];
        let link_keys = wrap_link_keys(
            workspace.workspace,
            link,
            &input,
            &secrets.wrapping_key,
            signer(&owner.0, &owner.1, &log),
            0,
            &owner.1.key,
        )
        .unwrap();
        steps.push(step(
            "workspace",
            workspace.workspace,
            vec![
                AnyObject::AuthorizationEntry(create).to_object(),
                AnyObject::LinkKeys(link_keys).to_object(),
            ],
            "ok",
        ));
        let guest_key = signing_key();
        let guest_certificate = GuestCertificateContent {
            workspace: workspace.workspace,
            link,
            guest: Id::random().unwrap(),
            signing_key: SignaturePublicKey(guest_key.verifying_key()),
            encryption_key: kem_public(),
            level: ShareLevel::Edit,
            expires: Some(1_850_000_000_000),
        }
        .sign(&secrets.grant_key)
        .unwrap();

        // Server requests signed by the member's and the owner's devices, at a
        // fixed time that the server's tests use as their clock.
        let requested = 1_800_000_000_000;
        // The guest's renewal of its registration, signed with its key at the
        // same time.
        let guest_renewal = crate::keys::GuestRenewalContent {
            workspace: workspace.workspace,
            link,
            guest_certificate: crate::keys::guest_certificate_hash(&guest_certificate),
            created: requested,
        }
        .sign(&guest_key)
        .unwrap();
        // The server recognizes a request by its content, so a repeated
        // operation is a new request with a later creation time.
        let request_at =
            |account: &TestAccount, device: &TestDevice, operation, content: Hash, created: u64| {
                let request = ServerRequestContent {
                    workspace: workspace.workspace,
                    resource,
                    operation,
                    created,
                    content,
                    signer: signer(account, device, &log),
                }
                .sign(&device.key)
                .unwrap();
                b64(&encode(&request))
            };
        let request = |account: &TestAccount, device: &TestDevice, operation, content: Hash| {
            request_at(account, device, operation, content, requested)
        };
        let published = b"# Published\n";
        let requests = serde_json::json!({
            "created": requested,
            "markdown": b64(published),
            "member_trash": request(&member.0, &member.1, ServerOperation::Trash, Hash::ZERO),
            "member_purge": request(&member.0, &member.1, ServerOperation::Purge, Hash::ZERO),
            "owner_trash": request(&owner.0, &owner.1, ServerOperation::Trash, Hash::ZERO),
            "owner_restore": request(&owner.0, &owner.1, ServerOperation::Restore, Hash::ZERO),
            "owner_purge": request(&owner.0, &owner.1, ServerOperation::Purge, Hash::ZERO),
            "owner_purge_again": request_at(&owner.0, &owner.1, ServerOperation::Purge, Hash::ZERO, requested + 1),
            "owner_publish": request(&owner.0, &owner.1, ServerOperation::Publish, publication_hash(published)),
            "owner_withdraw": request(&owner.0, &owner.1, ServerOperation::Withdraw, Hash::ZERO),
            "member_publish": request(&member.0, &member.1, ServerOperation::Publish, publication_hash(published)),
        });

        // Invitations signed at the same time: the owner may add members, the
        // member (an editor) may not.
        let invitation = |account: &TestAccount, device: &TestDevice, email: &str| {
            let invitation = crate::sync::InvitationContent {
                workspace: workspace.workspace,
                email: crate::sync::invitation_email(email),
                role: workspace.viewer,
                created: requested,
                signer: signer(account, device, &log),
            }
            .sign(&device.key)
            .unwrap();
            b64(&encode(&invitation))
        };
        let invitations = serde_json::json!({
            "created": requested,
            "owner": invitation(&owner.0, &owner.1, "invitee@example.com"),
            "member": invitation(&member.0, &member.1, "invitee@example.com"),
        });

        // Requests to join the owner's account, made at the same time by new
        // devices; one was made too long before.
        let enrollment = |created: u64| {
            let device = Id::random().unwrap();
            let nonce = crate::account::EnrollmentNonce::new(owner.0.account, device).unwrap();
            let request = crate::account::EnrollmentRequest {
                account: owner.0.account,
                device,
                signing_key: SignaturePublicKey(signing_key().verifying_key()),
                encryption_key: kem_public(),
                nonce_commitment: nonce.commitment(),
                created,
                description: b"Firefox on Linux".to_vec(),
            };
            b64(&encode(&Submission {
                objects: vec![AnyObject::EnrollmentRequest(request).to_object()],
            }))
        };
        let enrollments = serde_json::json!({
            "created": requested,
            "requests": (0..7).map(|_| enrollment(requested)).collect::<Vec<_>>(),
            "stale": enrollment(requested - 6 * 60 * 1000),
        });

        // A later record of the owner's account log: a second device.
        owner.0.device(DeviceKind::Full);
        steps.push(step(
            "account",
            owner.0.account,
            vec![AnyObject::AccountRecord(owner.0.records.last().unwrap().clone()).to_object()],
            "ok",
        ));

        let scenario = serde_json::json!({
            "owner": b64(&owner.0.account.0),
            "member": b64(&member.0.account.0),
            "workspace": b64(&workspace.workspace.0),
            "resource": b64(&resource.0),
            "link": b64(&link.0),
            "attachment": attachment,
            "snapshot": snapshot,
            "access_token": b64(secrets.access_token.as_slice()),
            "guest_certificate": b64(&encode(&guest_certificate)),
            "guest_renewal": b64(&encode(&guest_renewal)),
            "requests": requests,
            "invitations": invitations,
            "enrollments": enrollments,
            "steps": steps,
        });
        std::fs::write(path, serde_json::to_string_pretty(&scenario).unwrap()).unwrap();
    }
}
