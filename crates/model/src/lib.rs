//! Shared domain DTOs, Web Worker RPC wire envelopes, permission bitmasks,
//! constants, base64url ID codecs, bounded ZIP codec, and UTF-8 / filename
//! utilities shared by `refmd-engine` and `refmd-app` (both Desktop and Web)
//! without pulling in cryptography or storage.

pub mod dto;
#[cfg(any(test, feature = "fuzzing"))]
pub mod fuzz;
pub mod fuzzy;
pub mod rpc;
pub mod theme_package;
pub mod util;
#[cfg(feature = "zip")]
pub mod zip;

pub use dto::*;
pub use rpc::*;
pub use theme_package::*;
pub use util::*;

/// Embedded AI coding agent skill (`SKILL.md`) shared by the CLI and desktop app.
pub const AGENT_SKILL_MD: &str = include_str!("../assets/SKILL.md");

/// Encodes a worker RPC envelope into a compact binary `postcard` payload for
/// `Worker.postMessage` / `BroadcastChannel.postMessage` (`Uint8Array`).
pub fn encode_wire<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, postcard::Error> {
    postcard::to_allocvec(value)
}

/// Decodes a worker RPC envelope produced by [`encode_wire`].
pub fn decode_wire<'a, T: serde::Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, postcard::Error> {
    postcard::from_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_round_trip() {
        let id = [0xfb; 16];
        assert_eq!(encode_id(&id), "-_v7-_v7-_v7-_v7-_v7-w");
        assert_eq!(decode_id(&encode_id(&id)), Some(id));
        assert_eq!(decode_id("short"), None);
    }

    #[test]
    fn splices_change_only_the_differing_span() {
        assert_eq!(splice("abc", "abc"), None);
        assert_eq!(splice("abc", "abXc"), Some((2, 0, "X")));
        assert_eq!(splice("hello world", "hello"), Some((5, 6, "")));
        assert_eq!(splice("wörld", "würld"), Some((1, 2, "ü")));
    }

    /// A browser whose data cannot be read is told so at start, and removes
    /// the data by naming its account.
    #[test]
    fn incompatible_data_is_reported_and_removed_by_account() {
        let start = Start::Incompatible {
            account: "AAAA".into(),
        };
        let text = serde_json::to_string(&start).unwrap();
        assert_eq!(text, r#"{"incompatible":{"account":"AAAA"}}"#);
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
        let omitted_percent = r#"{"opening_progress":{"step":"loading_workspaces"}}"#;
        assert_eq!(
            serde_json::from_str::<WorkerMessage>(omitted_percent).unwrap(),
            WorkerMessage::OpeningProgress {
                step: OpeningStep::LoadingWorkspaces,
                percent: None,
            }
        );
    }

    #[test]
    fn binary_wire_envelopes_round_trip() {
        let request = Request {
            id: 7,
            call: Call::SetText {
                workspace: encode_id(&[1; 16]),
                resource: encode_id(&[2; 16]),
                text: "# Heading\n\nBody".into(),
            },
        };
        let bytes = encode_wire(&request).unwrap();
        assert_eq!(decode_wire::<Request>(&bytes).unwrap(), request);

        let messages = [
            WorkerMessage::Ready,
            WorkerMessage::Response {
                id: 7,
                result: Ok(Reply::Started {
                    start: Start::Open {
                        account: encode_id(&[1; 16]),
                        enrolled: true,
                    },
                }),
            },
            WorkerMessage::Response {
                id: 8,
                result: Ok(Reply::Invited {
                    invited: Invited::Added {
                        account: encode_id(&[3; 16]),
                        identity_changed: false,
                    },
                }),
            },
            WorkerMessage::Enrollment {
                progress: Enrolling::Compare {
                    emoji: vec![0, 1, 2],
                },
            },
            WorkerMessage::Status {
                status: Status::Offline {
                    reason: "offline".into(),
                },
            },
            WorkerMessage::Presence {
                workspace: "ws".into(),
                resource: "doc".into(),
                device: "dev".into(),
                sender: PresenceSender::Member {
                    account: "acc".into(),
                    email: Some("a@b.c".into()),
                },
                anchor: 1,
                head: 2,
                view_presence: None,
            },
        ];
        for message in messages {
            let bytes = encode_wire(&message).unwrap();
            assert_eq!(decode_wire::<WorkerMessage>(&bytes).unwrap(), message);
        }
    }

    #[test]
    fn bus_and_tab_wire_envelopes_round_trip_and_match_incoming_bus_indices() {
        let leader = BusMessage::LeaderHere {
            leader: "leader-1".into(),
        };
        let leader_bytes = encode_wire(&leader).unwrap();
        assert_eq!(decode_wire::<BusMessage>(&leader_bytes).unwrap(), leader);
        assert_eq!(
            decode_wire::<IncomingBusMessage>(&leader_bytes).unwrap(),
            IncomingBusMessage::LeaderHere {
                leader: "leader-1".into(),
            }
        );

        let tab_here = BusMessage::TabHere {
            tab: "tab-42".into(),
        };
        let tab_bytes = encode_wire(&tab_here).unwrap();
        assert_eq!(decode_wire::<BusMessage>(&tab_bytes).unwrap(), tab_here);
        assert_eq!(
            decode_wire::<IncomingBusMessage>(&tab_bytes).unwrap(),
            IncomingBusMessage::TabHere {
                tab: "tab-42".into(),
            }
        );

        let event = BusMessage::Event {
            message: WorkerMessage::CaughtUp,
        };
        let event_bytes = encode_wire(&event).unwrap();
        assert_eq!(decode_wire::<BusMessage>(&event_bytes).unwrap(), event);
        assert!(decode_wire::<IncomingBusMessage>(&event_bytes).is_err());

        let event_except = BusMessage::EventExcept {
            exclude: "tab-42".into(),
            message: WorkerMessage::CaughtUp,
        };
        let except_bytes = encode_wire(&event_except).unwrap();
        assert_eq!(
            decode_wire::<BusMessage>(&except_bytes).unwrap(),
            event_except
        );
        assert!(decode_wire::<IncomingBusMessage>(&except_bytes).is_err());

        for tab_msg in [
            TabMessage::Connected {
                leader: "leader-1".into(),
                status: Status::Online,
            },
            TabMessage::Response {
                message: WorkerMessage::Response {
                    id: 9,
                    result: Ok(Reply::Done),
                },
            },
        ] {
            let bytes = encode_wire(&tab_msg).unwrap();
            assert_eq!(decode_wire::<TabMessage>(&bytes).unwrap(), tab_msg);
        }
    }
}
