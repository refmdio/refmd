//! Tests for the platform-agnostic HTTP API client (`core::api_client`) and
//! Phoenix channel wire helpers (`core::channel_wire`).

use std::collections::VecDeque;
use std::sync::Mutex;

use base64ct::{Base64, Base64UrlUnpadded, Encoding as _};
use phoenix_channel_client::Reply;
use phoenix_channel_runtime::{Payload, ReplyStatus};
use refmd_protocol::federation::FederatedHandle;
use refmd_protocol::sync::{AnyObject, ObjectBatch, StoredObject};
use refmd_protocol::wire::{Id, encode};
use rstest::rstest;
use serde_json::json;

use crate::api_client::{
    self, ApiError, ApiTransport, EngineAccess, FederatedInviteOutcome, LinkInfo, RawResponse,
    WorkflowError,
};
use crate::channel_wire::{self, ChannelRpc, ClientError, ScopeEvent, Sent};
use crate::document::KIND_MARKDOWN;
use crate::testing::{LocalServer, person, role};
use crate::{Engine, Error, Scope, ShareLevel};

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

struct MockTransport {
    responses: Mutex<VecDeque<Result<RawResponse, String>>>,
    requests: Mutex<Vec<(String, String, Option<String>)>>,
}

impl MockTransport {
    fn new(responses: Vec<Result<RawResponse, String>>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::default(),
        }
    }

    fn ok_json(status: u16, value: serde_json::Value) -> Result<RawResponse, String> {
        Ok(RawResponse {
            status,
            body: value.to_string().into_bytes(),
        })
    }

    fn status(status: u16) -> Result<RawResponse, String> {
        Ok(RawResponse {
            status,
            body: Vec::new(),
        })
    }
}

impl ApiTransport for MockTransport {
    type Error = String;

    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<RawResponse, Self::Error> {
        self.requests.lock().unwrap().push((
            method.to_owned(),
            path.to_owned(),
            body.map(|(_, b)| String::from_utf8_lossy(b).into_owned()),
        ));
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("mock response available")
    }
}

struct MutexEngine(Mutex<Engine>);

impl EngineAccess for MutexEngine {
    fn with_engine<R>(
        &self,
        body: impl FnOnce(&mut Engine) -> Result<R, Error>,
    ) -> Result<R, Error> {
        body(&mut self.0.lock().unwrap())
    }
}

// ============================================================================
// 1. ApiError & HTTP status mapping BVA (400/401/403/404/409/413/429/500)
// ============================================================================

#[rstest]
#[case::bad_request(400)]
#[case::unauthorized(401)]
#[case::forbidden(403)]
#[case::not_found(404)]
#[case::conflict(409)]
#[case::payload_too_large(413)]
#[case::rate_limited(429)]
#[case::internal_server_error(500)]
fn api_client_maps_http_error_statuses_and_structured_error_codes(#[case] status: u16) {
    block_on(async {
        // Without JSON body -> ApiError::Server(status)
        let transport = MockTransport::new(vec![MockTransport::status(status)]);
        let err = api_client::json_action(&transport, "POST", "/api/test", None)
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::Server(s) if s == status));
        assert_eq!(
            err.into_ui_error(|s| format!("http-{s}")),
            format!("http-{status}")
        );

        // With structured {"error": "code"} -> ApiError::Code("code")
        let transport = MockTransport::new(vec![MockTransport::ok_json(
            status,
            json!({"error": "custom_code"}),
        )]);
        let err = api_client::json_action(&transport, "POST", "/api/test", None)
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::Code(ref c) if c == "custom_code"));
        assert_eq!(err.into_ui_error(|_| "ignored".into()), "custom_code");
    });

    let transport_err: ApiError<&str> = ApiError::Transport("network down");
    assert_eq!(transport_err.into_ui_error(|_| "x".into()), "network down");
    let pub_err: ApiError<&str> = ApiError::Publication("quota".into());
    assert_eq!(pub_err.into_ui_error(|_| "x".into()), "quota");
}

#[test]
fn api_client_account_security_and_session_endpoints() {
    let ws = Id([0x11; 16]);
    let att = Id([0x22; 16]);
    assert!(api_client::chunk_path(ws, att, 3).ends_with("/chunks/3"));
    assert!(api_client::guest_chunk_path(ws, att, 4).starts_with("/api/guests/workspaces/"));

    block_on(async {
        let transport = MockTransport::new(vec![
            MockTransport::status(204),
            MockTransport::ok_json(
                200,
                json!({
                    "email": "ada@example.com",
                    "has_password": true,
                    "passkey_count": 1,
                    "passkeys": [{
                        "id": "pk1",
                        "label": "YubiKey",
                        "inserted_at": "2026-01-01",
                        "last_used_at": "2026-01-02"
                    }],
                    "methods": ["password", "passkey"],
                    "linked_providers": ["github"],
                    "oidc_provider": "okta",
                    "oidc_providers": [
                        {"id": "oidc", "slug": "oidc", "name": "Okta"},
                        {"id": "oidc:corp", "slug": "corp", "name": "Corp SSO"}
                    ]
                }),
            ),
            MockTransport::status(200),
            MockTransport::status(200),
            MockTransport::status(200),
            MockTransport::status(200),
            MockTransport::status(200),
            MockTransport::status(200),
            MockTransport::status(200),
            MockTransport::status(200),
            MockTransport::ok_json(
                200,
                json!({
                    "has_password": true,
                    "email": "ada@example.com",
                    "personal_workspaces": ["ws1"],
                    "blocking_shared_workspaces": [],
                    "shared_workspaces": ["ws2"]
                }),
            ),
            MockTransport::status(200),
            MockTransport::status(200),
            MockTransport::ok_json(
                200,
                json!({
                    "account_bytes_used": 512,
                    "account_bytes_limit": 1048576,
                    "workspace_bytes_limit": 2097152,
                    "max_attachment_bytes": 1048576,
                    "workspaces": []
                }),
            ),
            MockTransport::ok_json(200, json!({"sessions": []})),
            MockTransport::status(200),
            MockTransport::ok_json(200, json!({"invitations": []})),
            MockTransport::status(200),
            MockTransport::status(200),
            MockTransport::ok_json(200, json!({"publications": []})),
        ]);

        api_client::sign_out_everywhere(&transport).await.unwrap();
        let auth = api_client::auth_methods(&transport).await.unwrap();
        assert_eq!(auth.email, "ada@example.com");
        assert!(auth.has_password);
        assert_eq!(auth.passkeys.len(), 1);
        assert_eq!(auth.linked_providers, vec!["github"]);
        assert_eq!(auth.oidc_provider.as_deref(), Some("okta"));
        assert_eq!(auth.oidc_providers.len(), 2);
        assert_eq!(auth.oidc_providers[1].id, "oidc:corp");
        assert_eq!(auth.oidc_providers[1].slug, "corp");
        assert_eq!(auth.oidc_providers[1].name.as_deref(), Some("Corp SSO"));

        api_client::set_password(&transport, Some("old"), Some("123456"), "new", "new")
            .await
            .unwrap();
        api_client::request_password_reset_code(&transport)
            .await
            .unwrap();
        api_client::remove_password(&transport).await.unwrap();
        api_client::rename_passkey(&transport, "pk1", "Backup")
            .await
            .unwrap();
        api_client::delete_passkey(&transport, "pk1").await.unwrap();
        api_client::unlink_provider(&transport, "github")
            .await
            .unwrap();
        api_client::request_email_change(&transport, "new@example.com")
            .await
            .unwrap();
        api_client::confirm_email_change(&transport, "new@example.com", "999999", Some("pw"))
            .await
            .unwrap();
        let preview = api_client::deletion_preview(&transport).await.unwrap();
        assert_eq!(preview.personal_workspaces, vec!["ws1"]);
        api_client::send_delete_account_code(&transport)
            .await
            .unwrap();
        api_client::delete_account(&transport, Some("pw"), Some("code"))
            .await
            .unwrap();
        let usage = api_client::account_usage(&transport).await.unwrap();
        assert_eq!(usage.account_bytes_used, 512);
        assert!(api_client::sessions(&transport).await.unwrap().is_empty());
        api_client::revoke_session(&transport, "oauth", "s1")
            .await
            .unwrap();
        assert!(
            api_client::received_invitations(&transport)
                .await
                .unwrap()
                .is_empty()
        );
        api_client::decline_invitation(&transport, "inv1")
            .await
            .unwrap();
        api_client::resend_invitation(&transport, ws, "bob@example.com")
            .await
            .unwrap();
        assert!(
            api_client::workspace_publications(&transport, ws)
                .await
                .unwrap()
                .is_empty()
        );
    });
}

#[test]
fn api_client_publications_invitations_handles_and_guest_endpoints() {
    let mut server = LocalServer::default();
    let (mut alice, a) = person(&mut server);
    let workspace = alice.create_workspace("Pubs", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let doc = alice
        .create_document(workspace, "Post", KIND_MARKDOWN, None, 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let viewer = role(&alice, workspace, "Viewer");
    let inv = alice
        .sign_invitation(workspace, "bob@example.com", viewer, 10)
        .unwrap();
    let inv_b64 = Base64UrlUnpadded::encode_string(&encode(&inv));
    let draft = crate::publication::PublicationDraft {
        title: "Post".to_owned(),
        markdown: "# Hello".to_owned(),
    };
    let acc_batch = ObjectBatch {
        objects: server
            .account_records(a)
            .into_iter()
            .enumerate()
            .map(|(i, r)| StoredObject {
                position: i as u64 + 1,
                stored: 1,
                object: AnyObject::AccountRecord(r).to_object(),
            })
            .collect(),
        caught_up: true,
    };
    let acc_batch_b64 = Base64::encode_string(&encode(&acc_batch));
    let eng_access = MutexEngine(Mutex::new(alice));

    block_on(async {
        let transport = MockTransport::new(vec![
            MockTransport::ok_json(201, json!({"url": "https://refmd.example/p/1"})),
            MockTransport::ok_json(
                200,
                json!({"url": "https://refmd.example/p/1", "listed": true}),
            ),
            MockTransport::status(404),
            MockTransport::status(200),
            MockTransport::status(201),
            MockTransport::ok_json(
                200,
                json!({"invitations": [{"email": "bob@example.com", "invitation": inv_b64, "accepted": false}]}),
            ),
            MockTransport::ok_json(
                200,
                json!({"account": crate::encode_id(&a), "log": acc_batch_b64}),
            ),
            MockTransport::ok_json(
                200,
                json!({"handle": "alice", "full_handle": "@alice:example.com", "server_name": "example.com", "federation_enabled": true}),
            ),
            MockTransport::ok_json(200, json!({"available": true})),
            MockTransport::ok_json(200, json!({"full_handle": "@alice:example.com"})),
            MockTransport::ok_json(200, json!({"level": "edit", "expires": 99999})),
            MockTransport::ok_json(200, json!({"token": "guest-tok-1"})),
        ]);

        let url = api_client::publish_document(
            &transport,
            &eng_access,
            workspace,
            doc,
            &draft,
            true,
            Some("en"),
            None,
            20,
        )
        .await
        .unwrap();
        assert_eq!(url, "https://refmd.example/p/1");
        assert_eq!(
            api_client::publication_status(&transport, workspace, doc)
                .await
                .unwrap(),
            Some(("https://refmd.example/p/1".to_owned(), true))
        );
        assert_eq!(
            api_client::publication_status(&transport, workspace, doc)
                .await
                .unwrap(),
            None
        );
        api_client::withdraw_document(&transport, &eng_access, workspace, doc, 21)
            .await
            .unwrap();
        api_client::submit_invitation(&transport, &inv)
            .await
            .unwrap();
        let held = api_client::held_invitations(&transport, workspace)
            .await
            .unwrap();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].0, "bob@example.com");

        let found = api_client::lookup_verified_account(
            &transport,
            &eng_access,
            "alice@example.com",
            workspace,
        )
        .await
        .unwrap();
        assert_eq!(found, Some(a));

        let info = api_client::account_handle(&transport).await.unwrap();
        assert_eq!(info.full_handle.as_deref(), Some("@alice:example.com"));
        assert!(
            api_client::check_handle_available(&transport, "alice")
                .await
                .unwrap()
        );
        let (full, recorded) =
            api_client::claim_handle_and_record(&transport, &eng_access, "alice", 22)
                .await
                .unwrap();
        assert_eq!(full, "@alice:example.com");
        assert!(recorded);

        let link = Id([0x55; 16]);
        let link_info = api_client::link_info(&transport, workspace, link, &[7u8; 32], |r| {
            channel_wire::format_link_error(r.status, r.json().as_ref())
        })
        .await
        .unwrap();
        assert_eq!(
            link_info,
            LinkInfo {
                level: ShareLevel::Edit,
                expires: Some(99999),
            }
        );
        let token = api_client::register_guest(
            &transport,
            workspace,
            link,
            &[7u8; 32],
            b"cert",
            b"renewal",
            |r| channel_wire::format_link_error(r.status, r.json().as_ref()),
        )
        .await
        .unwrap();
        assert_eq!(token.as_str(), "guest-tok-1");
    });
}

#[test]
fn api_client_federated_invite_workflows_and_error_paths() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let (mut bob, b) = person(&mut server);
    bob.set_home_server("remote.example", 2).unwrap();
    server.sync(&mut bob).unwrap();

    let workspace = alice.create_workspace("FedTeam", 3).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = role(&alice, workspace, "Editor");

    let bob_batch = ObjectBatch {
        objects: server
            .account_records(b)
            .into_iter()
            .enumerate()
            .map(|(i, r)| StoredObject {
                position: i as u64 + 1,
                stored: 1,
                object: AnyObject::AccountRecord(r).to_object(),
            })
            .collect(),
        caught_up: true,
    };
    let bob_batch_b64 = Base64::encode_string(&encode(&bob_batch));
    let handle = FederatedHandle::parse("@bob:remote.example").unwrap();
    let alice_access = MutexEngine(Mutex::new(alice));
    let bob_access = MutexEngine(Mutex::new(bob));

    block_on(async {
        // Send federated invite via handle lookup + POST /api/federated-invites.
        let transport = MockTransport::new(vec![
            MockTransport::ok_json(
                200,
                json!({
                    "account": crate::encode_id(&b),
                    "home_server": "remote.example",
                    "log": bob_batch_b64,
                }),
            ),
            MockTransport::status(200),
        ]);
        let outcome = api_client::send_federated_handle_invite(
            &transport,
            &alice_access,
            workspace,
            &handle,
            editor,
            100,
        )
        .await
        .unwrap();
        assert_eq!(outcome, FederatedInviteOutcome::Sent);

        // Extract the signed invite from the recorded POST body and feed it to Bob!
        let post_body: serde_json::Value =
            serde_json::from_str(transport.requests.lock().unwrap()[1].2.as_deref().unwrap())
                .unwrap();
        let raw_invite_b64 = post_body["invite"].as_str().unwrap().to_owned();

        let bob_transport = MockTransport::new(vec![
            MockTransport::ok_json(
                200,
                json!({
                    "invites": [{
                        "id": "inv-1",
                        "invite_hash": "hash-1",
                        "workspace": crate::encode_id(&workspace),
                        "inviter_account": crate::encode_id(&Id([1u8; 16])),
                        "inviter_server": "local.example",
                        "role": crate::encode_id(&editor),
                        "invite": raw_invite_b64,
                        "expires_at": "2027-01-01T00:00:00Z",
                        "received_at": "2026-01-01T00:00:00Z"
                    }]
                }),
            ),
            MockTransport::ok_json(200, json!({"workspace": crate::encode_id(&workspace)})),
            MockTransport::status(200),
        ]);
        let listed = api_client::list_federated_invites_with_previews(&bob_transport, &bob_access)
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].preview_name.as_deref(), Some("FedTeam"));

        let accepted_ws = api_client::accept_federated_invite_b64(
            &bob_transport,
            &bob_access,
            "inv-1",
            &raw_invite_b64,
            101,
        )
        .await
        .unwrap();
        assert_eq!(accepted_ws, workspace);

        api_client::decline_federated_invite(&bob_transport, "inv-1")
            .await
            .unwrap();

        // Invalid base64 invite payload -> WorkflowError::Invalid.
        let invalid = api_client::accept_federated_invite_b64(
            &bob_transport,
            &bob_access,
            "inv-1",
            "!!!not-base64!!!",
            101,
        )
        .await;
        assert!(matches!(invalid, Err(WorkflowError::Invalid(_))));
    });
}

// ============================================================================
// 2. channel_wire payload parsers & ChannelRpc helpers
// ============================================================================

#[rstest]
#[case::revoked(403, Some(json!({"error": "revoked"})), "turned off")]
#[case::expired(410, Some(json!({"error": "expired"})), "expired")]
#[case::full(403, Some(json!({"error": "full"})), "as many people")]
#[case::registered(403, Some(json!({"error": "registered"})), "renewed")]
#[case::not_found(404, Some(json!({"error": "not_found"})), "doesn't exist")]
#[case::fallback_500(500, None, "status 500")]
fn format_link_error_matrix(
    #[case] status: u16,
    #[case] body: Option<serde_json::Value>,
    #[case] expected_substr: &str,
) {
    let msg = channel_wire::format_link_error(status, body.as_ref());
    assert!(msg.contains(expected_substr), "got: {msg}");
}

#[test]
fn channel_wire_parsers_and_topics_cover_valid_and_malformed_payloads() {
    let ws = Id([1u8; 16]);
    let res = Id([2u8; 16]);
    let acct = Id([3u8; 16]);
    assert!(channel_wire::topic(Scope::Account(acct)).starts_with("account:"));
    assert!(channel_wire::topic(Scope::Workspace(ws)).starts_with("workspace:"));
    assert!(channel_wire::resource_topic(ws, res).starts_with("resource:"));

    assert_eq!(
        channel_wire::workspace_list(&json!({"workspaces": [crate::encode_id(&ws), "bad"]})),
        vec![ws]
    );
    assert_eq!(
        channel_wire::parse_link_info(&json!({"level": "view"})),
        Some((ShareLevel::View, None))
    );
    assert_eq!(
        channel_wire::parse_link_info(&json!({"level": "comment", "expires": 42})),
        Some((ShareLevel::Comment, Some(42)))
    );
    assert_eq!(
        channel_wire::parse_link_info(&json!({"level": "edit"})),
        Some((ShareLevel::Edit, None))
    );
    assert_eq!(
        channel_wire::parse_link_info(&json!({"level": "unknown"})),
        None
    );

    let bin = Payload::Binary(vec![1, 2, 3]);
    assert_eq!(channel_wire::binary(&bin), Some(&[1, 2, 3][..]));
    assert_eq!(channel_wire::reply_binary(&bin), Some(&[1, 2, 3][..]));
    assert_eq!(channel_wire::json_payload(&bin), None);

    let nested_bin = Payload::Reply {
        status: "ok".to_owned(),
        response: Box::new(bin),
    };
    assert_eq!(
        channel_wire::reply_binary(&nested_bin),
        Some(&[1, 2, 3][..])
    );

    let trash_payload = Payload::Json(json!({
        "trashed": [{"resource": crate::encode_id(&res), "by": crate::encode_id(&acct)}]
    }));
    assert_eq!(
        channel_wire::parse_trash_state(&trash_payload),
        Some(vec![(res, acct)])
    );
    assert_eq!(
        channel_wire::parse_devices_online(&Payload::Json(json!({"full": 4}))),
        Some(4)
    );
    assert_eq!(
        channel_wire::parse_invitations_waiting(&Payload::Json(json!({"count": 2}))),
        Some(2)
    );
    assert_eq!(
        channel_wire::parse_federated_invite_received(&Payload::Json(
            json!({"workspace": crate::encode_id(&ws)})
        )),
        Some(ws)
    );
    let inv_ev = channel_wire::parse_invitation_accepted(&Payload::Json(json!({
        "email": "bob@example.com",
        "account": crate::encode_id(&acct),
        "workspace": crate::encode_id(&ws),
    })));
    assert!(matches!(
        inv_ev,
        Some(ScopeEvent::InvitationAccepted {
            invitation: None,
            ..
        })
    ));
}

struct MockChannelRpc {
    replies: Mutex<VecDeque<Result<Reply, ClientError>>>,
}

impl MockChannelRpc {
    fn new(replies: Vec<Result<Reply, ClientError>>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
        }
    }
}

impl ChannelRpc for MockChannelRpc {
    async fn rpc(&self, _event: &str, _payload: Payload) -> Result<Reply, ClientError> {
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("mock reply")
    }
}

#[test]
fn channel_wire_rpc_helpers_flush_fetch_and_error_paths() {
    let mut server = LocalServer::default();
    let (mut alice, a) = person(&mut server);
    let workspace = alice.create_workspace("Wire", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let (_bob, b) = person(&mut server);
    let doc = alice
        .create_document(workspace, "Doc", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice.set_document_text(workspace, doc, "hi", 4).unwrap();
    let ws_scope = Scope::Workspace(workspace);

    let req = alice
        .sign_server_request(
            workspace,
            doc,
            refmd_protocol::sync::ServerOperation::Trash,
            None,
            10,
        )
        .unwrap();
    let acct_batch = ObjectBatch {
        objects: server
            .account_records(b)
            .into_iter()
            .enumerate()
            .map(|(i, r)| StoredObject {
                position: i as u64 + 1,
                stored: 1,
                object: AnyObject::AccountRecord(r).to_object(),
            })
            .collect(),
        caught_up: true,
    };

    block_on(async {
        // flush_channel: Ok with positions, then Error with reason.
        let rpc = MockChannelRpc::new(vec![
            Ok(Reply {
                status: ReplyStatus::Ok,
                response: Payload::Json(json!({"positions": [10, 11]})),
            }),
            Ok(Reply {
                status: ReplyStatus::Error,
                response: Payload::Json(json!({"reason": "conflict"})),
            }),
        ]);
        let sent = channel_wire::flush_channel(&rpc, ws_scope, |f| {
            f(&mut alice).map_err(ClientError::Engine)
        })
        .await
        .unwrap();
        assert_eq!(
            sent,
            vec![
                Sent::Stored(vec![10, 11]),
                Sent::Rejected("conflict".to_owned()),
            ]
        );

        // request_account_records_on: Ok binary + Error -> Forbidden.
        let rpc = MockChannelRpc::new(vec![
            Ok(Reply {
                status: ReplyStatus::Ok,
                response: Payload::Binary(encode(&acct_batch)),
            }),
            Ok(Reply {
                status: ReplyStatus::Error,
                response: Payload::Json(json!({})),
            }),
        ]);
        let acct_changes = channel_wire::request_account_records_on(&rpc, b, 0, |f| {
            f(&mut alice).map_err(ClientError::Engine)
        })
        .await
        .unwrap();
        assert!(acct_changes.accounts.contains(&b));
        assert!(matches!(
            channel_wire::request_account_records_on(&rpc, b, 0, |f| {
                f(&mut alice).map_err(ClientError::Engine)
            })
            .await,
            Err(ClientError::Forbidden)
        ));

        // fetch_resource_on: Account scope no-op, multi-page pagination, and Error -> Forbidden.
        let rpc = MockChannelRpc::new(vec![
            Ok(Reply {
                status: ReplyStatus::Ok,
                response: Payload::Binary(encode(&ObjectBatch {
                    objects: vec![],
                    caught_up: true,
                })),
            }),
            Ok(Reply {
                status: ReplyStatus::Error,
                response: Payload::Json(json!({})),
            }),
        ]);
        assert!(
            channel_wire::fetch_resource_on(&rpc, Scope::Account(a), doc, |f| {
                f(&mut alice).map_err(ClientError::Engine)
            })
            .await
            .unwrap()
            .documents
            .is_empty()
        );
        let empty_changes = channel_wire::fetch_resource_on(&rpc, ws_scope, doc, |f| {
            f(&mut alice).map_err(ClientError::Engine)
        })
        .await
        .unwrap();
        assert!(empty_changes.documents.is_empty());
        assert!(matches!(
            channel_wire::fetch_resource_on(&rpc, ws_scope, doc, |f| {
                f(&mut alice).map_err(ClientError::Engine)
            })
            .await,
            Err(ClientError::Forbidden)
        ));

        // resource_request_on & dismiss_invitation_on.
        let rpc = MockChannelRpc::new(vec![
            Ok(Reply {
                status: ReplyStatus::Ok,
                response: Payload::Json(json!({})),
            }),
            Ok(Reply {
                status: ReplyStatus::Error,
                response: Payload::Json(json!({"reason": "pending"})),
            }),
            Ok(Reply {
                status: ReplyStatus::Ok,
                response: Payload::Json(json!({})),
            }),
        ]);
        assert_eq!(
            channel_wire::resource_request_on(&rpc, "trash", &req)
                .await
                .unwrap(),
            Ok(())
        );
        assert_eq!(
            channel_wire::resource_request_on(&rpc, "trash", &req)
                .await
                .unwrap(),
            Err("pending".to_owned())
        );
        channel_wire::dismiss_invitation_on(&rpc, "bob@example.com", workspace)
            .await
            .unwrap();
    });
}
