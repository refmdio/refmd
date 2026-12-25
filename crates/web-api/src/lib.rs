//! The messages between the web client's user interface, on the page's main
//! thread, and its engine in a dedicated worker (docs/storage.md, section 3).
//! Shared domain DTOs and helpers live in `refmd-model` and are re-exported
//! here for convenience.

pub mod rpc;

pub use refmd_model::*;
pub use rpc::*;

#[cfg(test)]
mod tests {
    use super::*;

    /// A browser whose data cannot be read is told so at start, and removes
    /// the data by naming its account.
    #[test]
    fn incompatible_data_is_reported_and_removed_by_account() {
        let start = Start::Incompatible {
            account: "AAAA".into(),
        };
        let text = serde_json::to_string(&start).unwrap();
        assert_eq!(text, r#"{"state":"incompatible","account":"AAAA"}"#);
        assert_eq!(serde_json::from_str::<Start>(&text).unwrap(), start);
        let call = Call::RemoveLocalData {
            account: "AAAA".into(),
        };
        let text = serde_json::to_string(&call).unwrap();
        assert_eq!(serde_json::from_str::<Call>(&text).unwrap(), call);
    }

    #[test]
    fn messages_round_trip_as_json() {
        let request = Request {
            id: 3,
            call: Call::SetText {
                workspace: encode_id(&[1; 16]),
                resource: encode_id(&[2; 16]),
                text: "# Title".into(),
            },
        };
        let text = serde_json::to_string(&request).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), request);
        let message = WorkerMessage::Response {
            id: 3,
            result: Ok(Reply::Started {
                start: Start::Open {
                    account: encode_id(&[1; 16]),
                    enrolled: true,
                },
            }),
        };
        let text = serde_json::to_string(&message).unwrap();
        assert_eq!(
            serde_json::from_str::<WorkerMessage>(&text).unwrap(),
            message
        );
    }

    #[test]
    fn sharing_and_enrollment_messages_round_trip() {
        let calls = [
            Call::CreateShareLink {
                workspace: encode_id(&[1; 16]),
                resource: encode_id(&[2; 16]),
                level: ShareLevel::Comment,
                expires: Some(1_700_000_000_000),
                guest_limit: Some(3),
                invitee_name: Some("Ada".into()),
                password: None,
            },
            Call::UnlockLink {
                url: "https://example.test/s/a/b#p.c".into(),
                password: "secret".into(),
            },
            Call::SetIdentityVerified {
                account: encode_id(&[3; 16]),
                verified: true,
            },
            Call::RestoreWithRecoveryKey {
                key: "ABCD-EFGH".into(),
            },
            Call::MoveDocument {
                workspace: encode_id(&[1; 16]),
                resource: encode_id(&[2; 16]),
                parent: None,
            },
        ];
        for call in calls {
            let request = Request { id: 1, call };
            let text = serde_json::to_string(&request).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), request);
        }
        let messages = [
            WorkerMessage::Enrollment {
                progress: Enrolling::Compare {
                    emoji: vec![0, 1, 2, 3, 4, 5, 63],
                },
            },
            WorkerMessage::Response {
                id: 2,
                result: Ok(Reply::Invited {
                    invited: Invited::Added {
                        account: encode_id(&[3; 16]),
                        identity_changed: false,
                    },
                }),
            },
            WorkerMessage::CaughtUp,
            WorkerMessage::OpeningProgress {
                step: OpeningStep::CheckingSignIn,
                percent: None,
            },
            WorkerMessage::OpeningProgress {
                step: OpeningStep::LoadingWorkspaces,
                percent: Some(45),
            },
            WorkerMessage::OpeningProgress {
                step: OpeningStep::OpeningNotes,
                percent: Some(100),
            },
        ];
        for message in messages {
            let text = serde_json::to_string(&message).unwrap();
            assert_eq!(
                serde_json::from_str::<WorkerMessage>(&text).unwrap(),
                message
            );
        }
        let omitted_percent = r#"{"kind":"opening_progress","step":"loading_workspaces"}"#;
        assert_eq!(
            serde_json::from_str::<WorkerMessage>(omitted_percent).unwrap(),
            WorkerMessage::OpeningProgress {
                step: OpeningStep::LoadingWorkspaces,
                percent: None,
            }
        );
    }
}
