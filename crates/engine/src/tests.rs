//! Tests of the engine's account flows.

use refmd_protocol::sync::{AccountView, AnyObject};

use crate::account::{account_id, create_account, device_keys};
use crate::outbox;
use crate::store::{DatabaseKey, Store};
use crate::{Error, Scope};

#[test]
fn creating_an_account_queues_records_the_server_admits() {
    let mut store = Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap();
    let created = create_account(&mut store, 1_700_000_000_000).unwrap();
    assert_eq!(account_id(&store).unwrap(), Some(created.account));
    assert_eq!(device_keys(&store).unwrap().unwrap().device, created.device);
    assert_eq!(created.recovery_key.split('-').count(), 14);

    let queued = outbox::pending(store.connection(), Scope::Account(created.account)).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].submission, created.submission);
    let types: Vec<_> = created
        .submission
        .objects
        .iter()
        .map(|object| object.parse().unwrap())
        .collect();
    assert!(matches!(types.last(), Some(AnyObject::RecoveryBackup(_))));

    // The same evaluation the server performs admits the submission.
    let mut view = AccountView::new(created.account);
    view.apply(&created.submission).unwrap();
    let log = view.log().unwrap();
    assert_eq!(log.sequence(), 3);
    assert!(log.device(&created.device).is_some());

    assert!(matches!(
        create_account(&mut store, 1),
        Err(Error::AccountExists)
    ));
}
