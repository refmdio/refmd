#![no_main]

use libfuzzer_sys::fuzz_target;
use refmd_protocol::account::RecoveryKey;
use refmd_protocol::federation::{
    FederatedHandle, is_valid_handle_localpart, is_valid_server_name,
};
use refmd_protocol::keys::{ShareLinkUrl, is_loopback};

fuzz_target!(|data: &[u8]| {
    let _ = is_valid_server_name(data);

    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };

    if let Ok(key) = RecoveryKey::from_text(text) {
        let formatted = key.to_text();
        let reparsed =
            RecoveryKey::from_text(&formatted).expect("formatted recovery key must re-parse");
        assert_eq!(reparsed.to_text().as_str(), formatted.as_str());
    }

    let _ = ShareLinkUrl::is_password_protected(text);
    let _ = ShareLinkUrl::parse(text);
    if let Some((url, password)) = text.split_once('\0') {
        let _ = ShareLinkUrl::parse_with_password(url, password);
    } else {
        let _ = ShareLinkUrl::parse_with_password(text, "");
    }

    if let Some(handle) = FederatedHandle::parse(text) {
        let canonical = handle.to_canonical();
        let reparsed = FederatedHandle::parse(&canonical).expect("canonical handle must re-parse");
        assert_eq!(reparsed, handle);
    }

    let _ = is_valid_handle_localpart(text);
    let _ = is_loopback(text);
});
