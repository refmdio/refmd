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
    let commitment = EnrollmentCommitment {
        account: Id([1; 16]),
        session: Id([2; 16]),
        commitment: Hash([3; 48]),
    };
    let object = AnyObject::EnrollmentCommitment(commitment).to_object();
    assert_eq!(object.object_type, ObjectType::EnrollmentCommitment);
    assert_eq!(
        object.parse().unwrap(),
        AnyObject::EnrollmentCommitment(commitment)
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
        after: 9,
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
    let ack = Acknowledgment { position: 3 };
    assert_eq!(decode::<Acknowledgment>(&encode(&ack)).unwrap(), ack);
}
