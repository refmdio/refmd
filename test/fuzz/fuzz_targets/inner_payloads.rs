#![no_main]

use libfuzzer_sys::fuzz_target;
use refmd_protocol::account::{
    AccountRecordContent, AccountSecrets, DeviceCertificate, EnrollmentNonce,
    EnrollmentNonceContext, EnrollmentTranscript, PreferencesPayload, RecoveryBackupContent,
};
use refmd_protocol::authorization::{
    AuthorizationEntryContent, EncryptedMetadata, PrivateSettings,
};
use refmd_protocol::content::{
    AuditRecord, CommentBody, ContentHeader, NotificationBody, SnapshotContent, UpdateBatchContent,
};
use refmd_protocol::federation::{
    AuthorizationEntryContentV2, ContentHeaderV2, EncryptedMetadataV2, FederatedInviteContent,
    GuestKeysV2, InviteAcceptanceContent, LinkKeysContentV2, ResourceKeyBatchContentV2,
    ResourceKeyItemV2, ScopedKeysV2, SnapshotContentV2, UpdateBatchContentV2,
    WorkspaceKeyDeliveryContentV2,
};
use refmd_protocol::keys::{
    GuestKeys, LinkKeysContent, ResourceKeyBatchContent, ResourceKeyItem, ScopedKeys,
    WorkspaceKeyDeliveryContent,
};
use refmd_protocol::wire::{Decode, Encode, decode, encode};

fn check_canonical<T: Decode + Encode>(bytes: &[u8]) {
    if let Ok(value) = decode::<T>(bytes) {
        let reencoded = encode(&value);
        assert_eq!(
            reencoded,
            bytes,
            "non-canonical inner decode accepted for {}",
            std::any::type_name::<T>()
        );
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&selector, payload)) = data.split_first() else {
        return;
    };

    match selector % 36 {
        0 => check_canonical::<CommentBody>(payload),
        1 => check_canonical::<AuditRecord>(payload),
        2 => check_canonical::<NotificationBody>(payload),
        3 => check_canonical::<EncryptedMetadata>(payload),
        4 => check_canonical::<EncryptedMetadataV2>(payload),
        5 => check_canonical::<AccountRecordContent>(payload),
        6 => check_canonical::<DeviceCertificate>(payload),
        7 => check_canonical::<AuthorizationEntryContent>(payload),
        8 => check_canonical::<AuthorizationEntryContentV2>(payload),
        9 => check_canonical::<FederatedInviteContent>(payload),
        10 => check_canonical::<InviteAcceptanceContent>(payload),
        11 => check_canonical::<ResourceKeyBatchContent>(payload),
        12 => check_canonical::<ResourceKeyBatchContentV2>(payload),
        13 => check_canonical::<ResourceKeyItem>(payload),
        14 => check_canonical::<ResourceKeyItemV2>(payload),
        15 => check_canonical::<LinkKeysContent>(payload),
        16 => check_canonical::<LinkKeysContentV2>(payload),
        17 => check_canonical::<GuestKeys>(payload),
        18 => check_canonical::<GuestKeysV2>(payload),
        19 => check_canonical::<ScopedKeys>(payload),
        20 => check_canonical::<ScopedKeysV2>(payload),
        21 => check_canonical::<WorkspaceKeyDeliveryContent>(payload),
        22 => check_canonical::<WorkspaceKeyDeliveryContentV2>(payload),
        23 => check_canonical::<ContentHeader>(payload),
        24 => check_canonical::<ContentHeaderV2>(payload),
        25 => check_canonical::<UpdateBatchContent>(payload),
        26 => check_canonical::<UpdateBatchContentV2>(payload),
        27 => check_canonical::<SnapshotContent>(payload),
        28 => check_canonical::<SnapshotContentV2>(payload),
        29 => check_canonical::<AccountSecrets>(payload),
        30 => check_canonical::<PreferencesPayload>(payload),
        31 => check_canonical::<RecoveryBackupContent>(payload),
        32 => check_canonical::<EnrollmentNonce>(payload),
        33 => check_canonical::<EnrollmentNonceContext>(payload),
        34 => check_canonical::<EnrollmentTranscript>(payload),
        _ => check_canonical::<PrivateSettings>(payload),
    }
});
