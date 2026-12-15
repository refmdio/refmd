//! Labels (wire format, section 10).
//!
//! Each role has its own type, so a label can be passed only to the operations
//! of the roles that the specification assigns to it.

use super::codec::{Encode, Writer};

macro_rules! label_type {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub struct $name(&'static str);

        impl $name {
            // The model of a label is its text.
            #[cfg_attr(hax, hax_lib::proverif::replace_body("text"))]
            const fn new(text: &'static str) -> Self {
                assert!(is_label(text), "labels are 1 to 255 bytes of printable ASCII");
                Self(text)
            }

            /// The label text.
            #[cfg_attr(hax, hax_lib::proverif::replace_body("self"))]
            pub const fn as_str(self) -> &'static str {
                self.0
            }

            /// The label bytes.
            #[cfg_attr(hax, hax_lib::proverif::replace_body("self"))]
            pub const fn as_bytes(self) -> &'static [u8] {
                self.0.as_bytes()
            }
        }

        impl Encode for $name {
            fn encode(&self, writer: &mut Writer) {
                writer.opaque(255, self.as_bytes());
            }
        }
    };
}

label_type! {
    /// A label used as a signature context string.
    SignatureLabel
}
label_type! {
    /// A label used as the first part of an HKDF `info` value.
    DerivationLabel
}
label_type! {
    /// A label used as the first part of an HPKE `info` value.
    HpkeLabel
}
label_type! {
    /// A label used as the first part of AEAD associated data, and to derive
    /// the sender key.
    AeadLabel
}
label_type! {
    /// A label used as the first part of a hash input.
    HashLabel
}

const fn is_label(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.is_empty() || bytes.len() > 255 {
        return false;
    }
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_graphic() {
            return false;
        }
        index += 1;
    }
    true
}

macro_rules! labels {
    ($module:ident: $type:ident { $($name:ident = $text:literal),+ $(,)? }) => {
        #[allow(missing_docs)]
        pub mod $module {
            use super::$type;
            $(pub const $name: $type = $type::new($text);)+

            /// Every label of this role.
            pub const ALL: &[$type] = &[$($name),+];
        }
    };
}

labels!(signature: SignatureLabel {
    AUTHORITY_RECORD = "refmd.v1.authority-record",
    DEVICE_CERTIFICATE = "refmd.v1.device-certificate",
    DEVICE_REVOCATION = "refmd.v1.device-revocation",
    ACCOUNT_ENCRYPTION_KEY = "refmd.v1.account-encryption-key",
    RECOVERY_KEY = "refmd.v1.recovery-key",
    AUTHORIZATION_ENTRY = "refmd.v1.authorization-entry",
    GUEST_CERTIFICATE = "refmd.v1.guest-certificate",
    GUEST_PROFILE = "refmd.v1.guest-profile",
    GUEST_RENEWAL = "refmd.v1.guest-renewal",
    UPDATE_BATCH = "refmd.v1.update-batch",
    SNAPSHOT = "refmd.v1.snapshot",
    COMMENT_EVENT = "refmd.v1.comment-event",
    ATTACHMENT = "refmd.v1.attachment",
    RESOURCE_KEY = "refmd.v1.resource-key",
    LINK_KEY = "refmd.v1.link-key",
    WORKSPACE_KEY = "refmd.v1.workspace-key",
    GUEST_KEY = "refmd.v1.guest-key",
    SCOPED_KEYS = "refmd.v1.scoped-keys",
    AUDIT_KEY = "refmd.v1.audit-key",
    AUDIT_ENTRY = "refmd.v1.audit-entry",
    NOTIFICATION = "refmd.v1.notification",
    SERVER_REQUEST = "refmd.v1.server-request",
    ENROLLMENT_RESPONSE = "refmd.v1.enrollment-response",
    ENROLLMENT_REVEAL = "refmd.v1.enrollment-reveal",
    ENROLLMENT_DECLINE = "refmd.v1.enrollment-decline",
    MEMBER_PROFILE = "refmd.v1.member-profile",
    INVITATION = "refmd.v1.invitation",
    ACCOUNT_PREFERENCES = "refmd.v1.account-preferences",
    HOME_SERVER = "refmd.v1.home-server",
    S2S_REQUEST = "refmd.v1.s2s-request",
    SERVER_KEYS = "refmd.v1.server-keys",
    AUTHORIZATION_ENTRY_V2 = "refmd.v2.authorization-entry",
    FEDERATED_INVITE = "refmd.v2.federated-invite",
    INVITE_ACCEPTANCE = "refmd.v2.invite-acceptance",
    WORKSPACE_KEY_V2 = "refmd.v2.workspace-key",
    RESOURCE_KEY_V2 = "refmd.v2.resource-key",
    LINK_KEY_V2 = "refmd.v2.link-key",
    GUEST_KEY_V2 = "refmd.v2.guest-key",
    GUEST_PROFILE_V2 = "refmd.v2.guest-profile",
    SCOPED_KEYS_V2 = "refmd.v2.scoped-keys",
    AUDIT_KEY_V2 = "refmd.v2.audit-key",
    AUDIT_ENTRY_V2 = "refmd.v2.audit-entry",
    UPDATE_BATCH_V2 = "refmd.v2.update-batch",
    SNAPSHOT_V2 = "refmd.v2.snapshot",
    COMMENT_EVENT_V2 = "refmd.v2.comment-event",
    ATTACHMENT_V2 = "refmd.v2.attachment",
    NOTIFICATION_V2 = "refmd.v2.notification",
    MEMBER_PROFILE_V2 = "refmd.v2.member-profile",
    RESOURCE_TRASH = "refmd.v2.resource-trash",
    RESOURCE_PURGE = "refmd.v2.resource-purge",
});

labels!(aead: AeadLabel {
    UPDATE_BATCH = "refmd.v1.update-batch",
    SNAPSHOT = "refmd.v1.snapshot",
    COMMENT_EVENT = "refmd.v1.comment-event",
    RESOURCE_KEY = "refmd.v1.resource-key",
    LINK_KEY = "refmd.v1.link-key",
    KEY_CHAIN = "refmd.v1.key-chain",
    WORKSPACE_METADATA = "refmd.v1.workspace-metadata",
    MEMBER_ADDRESS = "refmd.v1.member-address",
    MEMBER_NAME = "refmd.v1.member-name",
    ATTACHMENT_CHUNK = "refmd.v1.attachment-chunk",
    PRESENCE = "refmd.v1.presence",
    GUEST_DISPLAY_NAME = "refmd.v1.guest-display-name",
    ACCOUNT_PREFERENCES = "refmd.v1.account-preferences",
    UPDATE_BATCH_V2 = "refmd.v2.update-batch",
    SNAPSHOT_V2 = "refmd.v2.snapshot",
    COMMENT_EVENT_V2 = "refmd.v2.comment-event",
    RESOURCE_KEY_V2 = "refmd.v2.resource-key",
    LINK_KEY_V2 = "refmd.v2.link-key",
    KEY_CHAIN_V2 = "refmd.v2.key-chain",
    RESOURCE_KEY_CHAIN_V2 = "refmd.v2.resource-key-chain",
    WORKSPACE_METADATA_V2 = "refmd.v2.workspace-metadata",
    MEMBER_ADDRESS_V2 = "refmd.v2.member-address",
    MEMBER_NAME_V2 = "refmd.v2.member-name",
    ATTACHMENT_CHUNK_V2 = "refmd.v2.attachment-chunk",
    PRESENCE_V2 = "refmd.v2.presence",
    GUEST_DISPLAY_NAME_V2 = "refmd.v2.guest-display-name",
});

labels!(hpke: HpkeLabel {
    WORKSPACE_KEY = "refmd.v1.workspace-key",
    GUEST_KEY = "refmd.v1.guest-key",
    SCOPED_KEYS = "refmd.v1.scoped-keys",
    AUDIT_KEY = "refmd.v1.audit-key",
    AUDIT_ENTRY = "refmd.v1.audit-entry",
    NOTIFICATION = "refmd.v1.notification",
    ACCOUNT_SECRETS = "refmd.v1.account-secrets",
    RECOVERY_BACKUP = "refmd.v1.recovery-backup",
    WORKSPACE_KEY_V2 = "refmd.v2.workspace-key",
    GUEST_KEY_V2 = "refmd.v2.guest-key",
    SCOPED_KEYS_V2 = "refmd.v2.scoped-keys",
    AUDIT_KEY_V2 = "refmd.v2.audit-key",
    AUDIT_ENTRY_V2 = "refmd.v2.audit-entry",
    NOTIFICATION_V2 = "refmd.v2.notification",
    INVITE_PREVIEW = "refmd.v2.invite-preview",
});

labels!(derivation: DerivationLabel {
    SENDER_KEY = "refmd.v1.sender-key",
    WORKSPACE_METADATA_KEY = "refmd.v1.workspace-metadata-key",
    CONTENT_KEY = "refmd.v1.content-key",
    METADATA_KEY = "refmd.v1.metadata-key",
    ATTACHMENT_KEY = "refmd.v1.attachment-key",
    COMMENT_KEY = "refmd.v1.comment-key",
    PRESENCE_KEY = "refmd.v1.presence-key",
    RECOVERY_SEED = "refmd.v1.recovery-seed",
    LINK_WRAPPING_KEY = "refmd.v1.link-wrapping-key",
    LINK_GRANT_KEY = "refmd.v1.link-grant-key",
    LINK_ACCESS_TOKEN = "refmd.v1.link-access-token",
    ENROLLMENT_NONCE = "refmd.v1.enrollment-nonce",
    ACCOUNT_PREFERENCES_KEY = "refmd.v1.account-preferences-key",
    SENDER_KEY_V2 = "refmd.v2.sender-key",
    WORKSPACE_METADATA_KEY_V2 = "refmd.v2.workspace-metadata-key",
    CONTENT_KEY_V2 = "refmd.v2.content-key",
    METADATA_KEY_V2 = "refmd.v2.metadata-key",
    ATTACHMENT_KEY_V2 = "refmd.v2.attachment-key",
    COMMENT_KEY_V2 = "refmd.v2.comment-key",
    PRESENCE_KEY_V2 = "refmd.v2.presence-key",
});

labels!(hash: HashLabel {
    ACCOUNT_FINGERPRINT = "refmd.v1.account-fingerprint",
    ACCOUNT_RECORD_HASH = "refmd.v1.account-record-hash",
    AUTHORIZATION_ENTRY_HASH = "refmd.v1.authorization-entry-hash",
    GUEST_CERTIFICATE_HASH = "refmd.v1.guest-certificate-hash",
    LINK_ACCESS_TOKEN_HASH = "refmd.v1.link-access-token-hash",
    CRDT_PEER = "refmd.v1.crdt-peer",
    ENROLLMENT_REQUEST = "refmd.v1.enrollment-request",
    ENROLLMENT_COMMITMENT = "refmd.v1.enrollment-commitment",
    ENROLLMENT_CODE = "refmd.v1.enrollment-code",
    RECOVERY_KEY_CHECK = "refmd.v1.recovery-key-check",
    SAFETY_NUMBER = "refmd.v1.safety-number",
    ATTACHMENT_CHUNKS = "refmd.v1.attachment-chunks",
    ATTACHMENT_CHUNKS_V2 = "refmd.v2.attachment-chunks",
    WORKSPACE_KEY_CHECK = "refmd.v1.workspace-key-check",
    RESOURCE_KEY_CHECK = "refmd.v1.resource-key-check",
    RESOURCE_KEY_LEAF = "refmd.v1.resource-key-leaf",
    RESOURCE_KEY_NODE = "refmd.v1.resource-key-node",
    S2S_BODY_HASH = "refmd.v1.s2s-body-hash",
    AUTHORIZATION_ENTRY_HASH_V2 = "refmd.v2.authorization-entry-hash",
    WORKSPACE_KEY_ID = "refmd.v2.workspace-key-id",
    RESOURCE_KEY_ID = "refmd.v2.resource-key-id",
    AUDIT_KEY_ID = "refmd.v2.audit-key-id",
    ROLE_ID_V2 = "refmd.v2.role-id",
    FEDERATED_INVITE_HASH = "refmd.v2.federated-invite-hash",
    RESOURCE_KEY_LEAF_V2 = "refmd.v2.resource-key-leaf",
    RESOURCE_KEY_NODE_V2 = "refmd.v2.resource-key-node",
    FRONTIER_HASH = "refmd.v2.frontier-hash",
});
