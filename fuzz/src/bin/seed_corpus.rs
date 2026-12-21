//! Generates structurally valid initial seed corpora under `fuzz/corpus/`
//! so libFuzzer explores deep parser and CRDT internals instead of bouncing
//! off outer magic-byte or framing checks.

use std::fs;
use std::path::Path;

use refmd_engine::document::Document;
use refmd_git_sync::{object, pack, pkt};
use refmd_git_transport::ssh_keys::{SshKeyKind, SshKeyPair};
use refmd_protocol::account::{
    AccountRecordBody, AccountRecordContent, AuthorityRecord, RecoveryKey,
};
use refmd_protocol::content::{
    AuditOperation, AuditRecord, CommentBody, ContentHeader, NotificationBody, NotificationType,
    seal_update_batch,
};
use refmd_protocol::federation::{
    AuthorizationRefV2, ContentHeaderV2, S2sRequestToSign, ServerKeyDocument,
    ServerKeyDocumentContent, ServerVerifyKey, SignerV2, seal_update_batch_v2,
};
use refmd_protocol::keys::ShareLinkUrl;
use refmd_protocol::suite::{
    KemSuite, SignatureSuite, kem::DecapsulationKey, signature::SigningKey,
};
use refmd_protocol::sync::{Object, ObjectType, ServerOperation, ServerRequestContent, Submission};
use refmd_protocol::wire::label::{aead as aead_label, hpke as hpke_label, signature as sig_label};
use refmd_protocol::wire::ops;
use refmd_protocol::wire::{
    AuthorizationRef, Hash, Id, KemPublicKey, SignaturePublicKey, Signer, encode,
};

fn write_seed(root: &Path, target: &str, name: &str, data: &[u8]) {
    let dir = root.join(target);
    fs::create_dir_all(&dir).expect("create corpus dir");
    fs::write(dir.join(name), data).expect("write seed");
}

fn tagged(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + payload.len());
    out.push(tag);
    out.extend_from_slice(payload);
    out
}

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus");

    // 1. Real CRDT seeds (Loro update, Loro snapshot, stored snapshot + update).
    {
        let mut doc = Document::fuzz_new(200).expect("new doc");
        doc.set_title("Seed Note").expect("set title");
        doc.replace_body("# Title\n\nBody with **bold**, `code`, and [[Other Note]].\n")
            .expect("set body");
        doc.set_tags(&["rust".to_owned(), "fuzz".to_owned()])
            .expect("set tags");
        doc.set_plugin_data("journal", Some(r#"{"day":"2026-12-18"}"#))
            .expect("set plugin data");

        let update = doc
            .fuzz_take_update()
            .expect("take update")
            .expect("non-empty update");
        let snapshot = doc.fuzz_snapshot().expect("snapshot");

        write_seed(&root, "crdt_import", "seed_update", &tagged(0, &update));
        write_seed(&root, "crdt_import", "seed_snapshot", &tagged(1, &snapshot));

        let mut pair = Vec::with_capacity(1 + snapshot.len() + update.len());
        pair.push(2);
        pair.extend_from_slice(&snapshot);
        pair.extend_from_slice(&update);
        write_seed(&root, "crdt_import", "seed_stored_pair", &pair);
    }

    // 2. Real signed & encrypted protocol seeds.
    {
        let signing_key = SigningKey::generate(SignatureSuite::MlDsa87).expect("signing key");
        let verifying_key = SignaturePublicKey(signing_key.verifying_key());
        let kem_key =
            DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).expect("kem key");
        let kem_pub = KemPublicKey(kem_key.encapsulation_key());

        let account = Id([0x11; 16]);
        let workspace = Id([0x22; 16]);
        let resource = Id([0x33; 16]);
        let cert_hash = Hash([0x44; 48]);
        let sym_key = [0x55u8; 32];

        let account_record_content = AccountRecordContent {
            account,
            sequence: 1,
            previous: Hash::ZERO,
            created: 1_700_000_000,
            body: AccountRecordBody::Authority(AuthorityRecord {
                generation: 0,
                identity_key: verifying_key.clone(),
                certification_key: verifying_key.clone(),
            }),
        };
        let account_record = ops::signed(
            &signing_key,
            sig_label::AUTHORITY_RECORD,
            account_record_content.clone(),
        )
        .expect("account record");
        let account_record_bytes = encode(&account_record);

        let header_v1 = ContentHeader {
            workspace,
            resource,
            key_version: 1,
            signer: Signer {
                authorization: AuthorizationRef {
                    sequence: 1,
                    entry: Hash([0x66; 48]),
                },
                account_sequence: 1,
                certificate: cert_hash,
            },
            sequence: 1,
        };
        let update_v1 =
            seal_update_batch(header_v1, &sym_key, b"hello", 0, &signing_key).expect("v1 update");
        let update_v1_bytes = encode(&update_v1);

        let header_v2 = ContentHeaderV2 {
            workspace,
            resource,
            resource_key_id: Hash([0x77; 48]),
            signer: SignerV2 {
                authorization: AuthorizationRefV2 {
                    heads: vec![Hash([0x88; 48])],
                },
                account_sequence: 1,
                certificate: cert_hash,
            },
            sequence: 1,
        };
        let update_v2 =
            seal_update_batch_v2(header_v2.clone(), b"hello v2", &sym_key, &signing_key, 0)
                .expect("v2 update");
        let update_v2_bytes = encode(&update_v2);

        let server_req = ServerRequestContent {
            workspace,
            resource,
            operation: ServerOperation::Trash,
            created: 1_700_000_000,
            content: Hash::ZERO,
            signer: Signer {
                authorization: AuthorizationRef {
                    sequence: 1,
                    entry: Hash([0x66; 48]),
                },
                account_sequence: 1,
                certificate: cert_hash,
            },
        }
        .sign(&signing_key)
        .expect("server request");

        let hpke_ct =
            ops::seal(&kem_pub.0, hpke_label::WORKSPACE_KEY, &account, b"wk").expect("hpke");
        let aead_ct = ops::encrypt(
            &sym_key,
            aead_label::UPDATE_BATCH,
            &resource,
            b"body",
            &cert_hash,
            0,
        )
        .expect("aead");

        let s2s_req = S2sRequestToSign {
            suite: SignatureSuite::MlDsa87,
            key_id: b"k1".to_vec(),
            origin: b"alpha.example".to_vec(),
            destination: b"beta.example".to_vec(),
            method: b"POST".to_vec(),
            path_and_query: b"/_refmd/federation/v1/submit".to_vec(),
            timestamp: 1_700_000_000,
            nonce: [0xbb; 16],
            body_sha384: Hash([0xaa; 48]),
        };
        let server_key_doc = ServerKeyDocument::sign(
            ServerKeyDocumentContent {
                server_name: b"alpha.example".to_vec(),
                valid_until_ts: 1_800_000_000,
                verify_keys: vec![ServerVerifyKey {
                    key_id: b"k1".to_vec(),
                    key: verifying_key,
                }],
                old_verify_keys: vec![],
            },
            b"k1".to_vec(),
            &signing_key,
            &[],
        )
        .expect("server key doc");

        let submission = Submission {
            objects: vec![Object {
                object_type: ObjectType::AccountRecord,
                bytes: account_record_bytes.clone(),
            }],
        };
        let submission_bytes = encode(&submission);

        // wire_objects seeds (index in ObjectType::ALL)
        let idx_of = |t: ObjectType| ObjectType::ALL.iter().position(|x| *x == t).unwrap() as u8;
        write_seed(
            &root,
            "wire_objects",
            "seed_account_record",
            &tagged(idx_of(ObjectType::AccountRecord), &account_record_bytes),
        );
        write_seed(
            &root,
            "wire_objects",
            "seed_update_v1",
            &tagged(idx_of(ObjectType::UpdateBatch), &update_v1_bytes),
        );
        write_seed(
            &root,
            "wire_objects",
            "seed_update_v2",
            &tagged(idx_of(ObjectType::UpdateBatchV2), &update_v2_bytes),
        );

        // wire_structures seeds
        write_seed(
            &root,
            "wire_structures",
            "seed_submission",
            &tagged(0, &submission_bytes),
        );
        write_seed(
            &root,
            "wire_structures",
            "seed_server_request",
            &tagged(5, &encode(&server_req)),
        );
        write_seed(
            &root,
            "wire_structures",
            "seed_server_key_doc",
            &tagged(11, &encode(&server_key_doc)),
        );
        write_seed(
            &root,
            "wire_structures",
            "seed_s2s_req",
            &tagged(12, &encode(&s2s_req)),
        );
        write_seed(
            &root,
            "wire_structures",
            "seed_hpke",
            &tagged(17, &encode(&hpke_ct)),
        );
        write_seed(
            &root,
            "wire_structures",
            "seed_aead",
            &tagged(18, &encode(&aead_ct)),
        );

        // inner_payloads seeds
        let comment_body = CommentBody {
            thread: resource,
            start: b"a".to_vec(),
            end: b"b".to_vec(),
            created: 1_700_000_000,
            text: b"Looks good!".to_vec(),
        };
        let audit_record = AuditRecord {
            operation: AuditOperation::Create,
            resource,
            time: 1_700_000_000,
        };
        let notification_body = NotificationBody {
            kind: NotificationType::Mention,
            workspace,
            resource,
            comment: None,
            excerpt: b"hi @alice".to_vec(),
            created: 1_700_000_000,
        };
        write_seed(
            &root,
            "inner_payloads",
            "seed_comment",
            &tagged(0, &encode(&comment_body)),
        );
        write_seed(
            &root,
            "inner_payloads",
            "seed_audit",
            &tagged(1, &encode(&audit_record)),
        );
        write_seed(
            &root,
            "inner_payloads",
            "seed_notification",
            &tagged(2, &encode(&notification_body)),
        );
        write_seed(
            &root,
            "inner_payloads",
            "seed_account_content",
            &tagged(5, &encode(&account_record_content)),
        );
        write_seed(
            &root,
            "inner_payloads",
            "seed_header_v1",
            &tagged(23, &encode(&header_v1)),
        );
        write_seed(
            &root,
            "inner_payloads",
            "seed_header_v2",
            &tagged(24, &encode(&header_v2)),
        );

        // account_view & workspace_views seeds
        let mut av_seed = Vec::new();
        av_seed.extend_from_slice(&account.0);
        av_seed.push(0);
        av_seed.extend_from_slice(&submission_bytes);
        write_seed(&root, "account_view", "seed_submission", &av_seed);

        write_seed(
            &root,
            "workspace_views",
            "seed_v1",
            &tagged(0, &submission_bytes),
        );
        write_seed(
            &root,
            "workspace_views",
            "seed_v2",
            &tagged(2, &submission_bytes),
        );

        // text_parsers seeds
        let rk = RecoveryKey::generate().expect("recovery key");
        write_seed(
            &root,
            "text_parsers",
            "seed_recovery",
            rk.to_text().as_bytes(),
        );
        write_seed(
            &root,
            "text_parsers",
            "seed_handle",
            b"@alice:alpha.example:8448",
        );
        let share = ShareLinkUrl {
            host: "refmd.example".to_owned(),
            loopback_http: false,
            workspace,
            link: resource,
            secret: zeroize::Zeroizing::new([0x2a; 32]),
        };
        write_seed(
            &root,
            "text_parsers",
            "seed_share_url",
            share.to_url().as_bytes(),
        );
    }

    // 3. Git codec seeds (valid packfile, pkt-line stream, tree, commit).
    {
        let blob = object::Object::new(object::Kind::Blob, b"# README\nHello Git!\n".to_vec());
        let tree_data = object::encode_tree(&[object::TreeEntry {
            mode: object::MODE_FILE.to_owned(),
            name: "README.md".to_owned(),
            id: blob.id(),
        }]);
        let tree = object::Object::new(object::Kind::Tree, tree_data.clone());
        let sig = object::Signature {
            name: "RefMD".to_owned(),
            email: "fuzzer@refmd.example".to_owned(),
            time: 1_700_000_000,
        };
        let commit_data = object::encode_commit(tree.id(), &[], &sig, "Initial commit\n");
        let commit = object::Object::new(object::Kind::Commit, commit_data.clone());
        let packfile = pack::write(&[blob, tree, commit]);

        let mut pkt_stream = Vec::new();
        pkt::line(
            &mut pkt_stream,
            "0000000000000000000000000000000000000000 HEAD\0side-band-64k",
        );
        pkt::flush(&mut pkt_stream);

        write_seed(&root, "git_codec", "seed_pack", &tagged(0, &packfile));
        write_seed(&root, "git_codec", "seed_pkt", &tagged(2, &pkt_stream));
        write_seed(&root, "git_codec", "seed_tree", &tagged(4, &tree_data));
        write_seed(&root, "git_codec", "seed_commit", &tagged(5, &commit_data));
        write_seed(
            &root,
            "git_codec",
            "seed_remote",
            &tagged(6, b"ssh://git@github.com:22/refmdio/refmd.git"),
        );
    }

    // 4. Plugins & Markdown seeds (SVG, plugin manifest, front matter, wiki links, fuzzy query).
    {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 40"><style>.a{fill:#333}</style><rect width="120" height="40"/><text x="10" y="25" class="a">Diagram</text></svg>"#;
        let manifest = br#"{"id":"sample","name":"Sample","version":"0.1.0","api":1,"scope":"personal","capabilities":["read_documents"]}"#;
        let front_matter = b"---\ntitle: Architecture\ntags:\n  - rust\n  - crypto\ndraft: false\n---\n# Heading\n- [x] Done\n";
        let wiki = b"[[Architecture#Heading|Arch]]";
        let fuzzy = b"rust !draft 'exact ^prefix suffix$";

        write_seed(&root, "plugins_and_markdown", "seed_svg", &tagged(0, svg));
        write_seed(
            &root,
            "plugins_and_markdown",
            "seed_manifest",
            &tagged(3, manifest),
        );
        write_seed(
            &root,
            "plugins_and_markdown",
            "seed_front_matter",
            &tagged(4, front_matter),
        );
        write_seed(&root, "plugins_and_markdown", "seed_wiki", &tagged(5, wiki));
        write_seed(
            &root,
            "plugins_and_markdown",
            "seed_fuzzy",
            &tagged(7, fuzzy),
        );
        write_seed(
            &root,
            "plugins_and_markdown",
            "seed_publication",
            &tagged(9, front_matter),
        );
    }

    // 5. Git transport seeds (OpenSSH key PEM, host-key signature, exec command, RPC JSON).
    {
        let keypair =
            SshKeyPair::generate(SshKeyKind::Ed25519, "seed@refmd").expect("generate ed25519 key");
        let pem = keypair
            .to_openssh_private_key()
            .expect("serialize openssh key");
        write_seed(
            &root,
            "git_transport",
            "seed_openssh_key",
            &tagged(0, pem.as_bytes()),
        );

        let pub_blob = keypair.public_key_blob();
        let exchange_hash = b"refmd-seed-exchange-hash-32bytes";
        let sig_blob = keypair.sign_ssh(exchange_hash);
        let mut host_sig_payload = Vec::new();
        host_sig_payload.extend_from_slice(&(pub_blob.len() as u16).to_le_bytes());
        host_sig_payload.extend_from_slice(&(sig_blob.len() as u16).to_le_bytes());
        host_sig_payload.extend_from_slice(&pub_blob);
        host_sig_payload.extend_from_slice(&sig_blob);
        host_sig_payload.extend_from_slice(exchange_hash);
        write_seed(
            &root,
            "git_transport",
            "seed_host_key_sig",
            &tagged(1, &host_sig_payload),
        );

        write_seed(
            &root,
            "git_transport",
            "seed_exec_cmd",
            &tagged(2, b"refmdio/refmd.git"),
        );

        let rpc_exec = serde_json::json!({
            "username": "git",
            "private_key": pem,
            "service": "git-upload-pack",
            "repo_path": "refmdio/refmd.git",
            "protocol_v2": true,
            "stdin": ""
        });
        write_seed(
            &root,
            "git_transport",
            "seed_rpc_exec",
            &tagged(3, rpc_exec.to_string().as_bytes()),
        );

        let rpc_keygen = serde_json::json!({
            "algorithm": "ssh-ed25519",
            "comment": "seed@refmd"
        });
        write_seed(
            &root,
            "git_transport",
            "seed_rpc_keygen",
            &tagged(4, rpc_keygen.to_string().as_bytes()),
        );
    }

    // 6. Transfer & Web API seeds (minimal ZIP, transfer markdown, Web API RPC JSON).
    {
        // Minimal valid empty ZIP archive (EOCD record only).
        let empty_zip = [
            0x50u8, 0x4b, 0x05, 0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        write_seed(
            &root,
            "transfer_and_web_api",
            "seed_zip",
            &tagged(0, &empty_zip),
        );

        let transfer_md = b"---\ntags: [rust, notes]\naliases: [Intro]\n---\nSee [[Architecture|Arch]] and [docs](./guide.md) #inline-tag\n";
        write_seed(
            &root,
            "transfer_and_web_api",
            "seed_transfer_md",
            &tagged(1, transfer_md),
        );

        let rpc_req = br#"{"id":1,"call":{"method":"remove_local_data","account":"AAAA"}}"#;
        write_seed(
            &root,
            "transfer_and_web_api",
            "seed_rpc_request",
            &tagged(3, rpc_req),
        );

        let worker_msg = br#"{"kind":"caught_up"}"#;
        write_seed(
            &root,
            "transfer_and_web_api",
            "seed_worker_message",
            &tagged(5, worker_msg),
        );
    }

    println!("Seeded corpora under {}", root.display());
}
