#![no_main]

use libfuzzer_sys::fuzz_target;
use refmd_protocol::sync::{AccountView, Object, ObjectType, Submission};
use refmd_protocol::wire::{Id, decode};

fuzz_target!(|data: &[u8]| {
    if data.len() < 17 {
        return;
    }
    let mut account_id = [0u8; 16];
    account_id.copy_from_slice(&data[..16]);
    let mode = data[16];
    let rest = &data[17..];

    let mut view = AccountView::new(Id(account_id));

    if mode & 1 == 0 {
        if let Ok(submission) = decode::<Submission>(rest) {
            let _ = submission.referenced_accounts(64);
            let _ = view.apply(&submission);
        }
    } else {
        let object_type = ObjectType::ALL[(mode as usize >> 1) % ObjectType::ALL.len()];
        let submission = Submission {
            objects: vec![Object {
                object_type,
                bytes: rest.to_vec(),
            }],
        };
        let _ = submission.referenced_accounts(64);
        let _ = view.apply(&submission);
    }
});
