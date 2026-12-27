//! Web shell failure classification, OPFS contention copy, pending sign-out
//! retry tracking, and share-link fragment preservation.

use gpui_kit::SharedString;

use crate::i18n::{tr, tr_with};

/// Context in which a web shell operation failed, determining the localized
/// user-facing message template when the error is not a storage-busy condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebFailureKind {
    EngineStart,
    OpenNotes,
    DeleteLocalData,
    GuestLink,
}

/// Whether `error` is a raw browser OPFS / synchronous-access-handle contention
/// message that should never be exposed verbatim in user-facing UI.
///
/// Explicitly excludes non-contention DOM exceptions (`QuotaExceededError`,
/// `SecurityError`, `NotSupportedError`, `NotAllowedError`), which `sqlite-wasm-vfs`
/// also prefixes with `"acquire sync access handle: ..."`.
pub fn is_storage_busy_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    if lower.contains("quotaexceedederror")
        || lower.contains("securityerror")
        || lower.contains("notsupportederror")
        || lower.contains("notallowederror")
    {
        return false;
    }
    lower.contains("nomodificationallowederror")
        || lower.contains("another open access handle")
        || lower.contains("access handle is already open")
        || lower.contains("already owned by another pool")
        || lower.contains("directoryinuse")
        || lower.contains("directory is already in use")
        || lower.contains("pool has open files")
        || lower.contains("another pool management operation is in progress")
        || lower.contains("file is in use")
        || lower.contains("database is locked")
        || lower.contains("locked")
}

/// Tracks whether a sign-out is in flight or failed awaiting retry so clicking
/// `[再試行]` on `Screen::Failed` retries sign-out (and wipes `account`) rather
/// than reopening the account via `Call::Start`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingSignOut {
    active: bool,
    account: Option<String>,
}

impl PendingSignOut {
    pub fn begin(&mut self, torn_down_account: Option<String>) {
        if let Some(account) = torn_down_account {
            self.account = Some(account);
        }
        self.active = true;
    }

    pub const fn is_active(&self) -> bool {
        self.active
    }

    pub fn account(&self) -> Option<&str> {
        self.account.as_deref()
    }

    pub fn finish(&mut self) -> Option<String> {
        self.active = false;
        self.account.take()
    }
}

/// Resolves the share-link URL to open on initial load or retry: records the
/// full URL when `#secret` is present, and restores the saved `#secret` URL on
/// retry when the browser address bar has stripped the fragment (even if query
/// parameters are present).
pub fn resolve_share_link_url(
    current_url: String,
    pending_share_url: &mut Option<String>,
) -> String {
    if current_url.contains('#') {
        *pending_share_url = Some(current_url.clone());
        current_url
    } else if let Some(saved) = pending_share_url.as_ref()
        && saved.split(['?', '#']).next() == current_url.split(['?', '#']).next()
    {
        saved.clone()
    } else {
        current_url
    }
}

/// Maps a raw web worker or browser error string to clean, localized
/// user-facing copy without leaking internal DOM/VFS exception dumps.
pub fn format_web_failure(kind: WebFailureKind, error: &str) -> SharedString {
    if is_storage_busy_error(error) {
        return tr("web.storage_busy");
    }
    match kind {
        WebFailureKind::EngineStart => tr_with("web.engine_failed", &[("error", error)]),
        WebFailureKind::OpenNotes => tr_with("web.open_failed", &[("error", error)]),
        WebFailureKind::DeleteLocalData => tr_with("web.delete_failed", &[("error", error)]),
        WebFailureKind::GuestLink => SharedString::from(error.to_owned()),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::{
        PendingSignOut, WebFailureKind, format_web_failure, is_storage_busy_error,
        resolve_share_link_url,
    };

    #[test]
    fn storage_busy_errors_map_to_clean_localized_copy_without_browser_jargon() {
        let raw_opfs = "acquire sync access handle: NoModificationAllowedError: Failed to execute 'createSyncAccessHandle' on 'FileSystemFileHandle': Access Handles cannot be created if there is another open Access Handle or Writable stream associated with the same file.";
        assert!(is_storage_busy_error(raw_opfs));
        assert!(is_storage_busy_error(
            "directory is already owned by another pool: \"refmd\""
        ));
        assert!(is_storage_busy_error(
            "DirectoryInUse(\"refmd-guest-abc-def\")"
        ));
        assert!(is_storage_busy_error("pool has open files"));
        assert!(is_storage_busy_error("database is locked"));

        // Non-contention `createSyncAccessHandle` DOMExceptions must NOT be
        // misclassified as transient storage-busy errors.
        let quota_err = "acquire sync access handle: QuotaExceededError: The requested file operation failed because there is not enough remaining storage quota.";
        assert!(!is_storage_busy_error(quota_err));
        assert!(!is_storage_busy_error(
            "acquire sync access handle: SecurityError: The operation is insecure."
        ));
        assert!(!is_storage_busy_error(
            "acquire sync access handle: NotSupportedError: SyncAccessHandle is unavailable."
        ));
        assert!(!is_storage_busy_error(
            "the server answered with status 503"
        ));
        assert_ne!(
            format_web_failure(WebFailureKind::OpenNotes, quota_err).as_ref(),
            "Another tab or a closing page is still releasing this browser's storage. Wait a moment and try again."
        );

        for contention in [
            raw_opfs,
            "directory is already owned by another pool: \"refmd\"",
            "pool has open files",
        ] {
            for kind in [
                WebFailureKind::EngineStart,
                WebFailureKind::OpenNotes,
                WebFailureKind::DeleteLocalData,
                WebFailureKind::GuestLink,
            ] {
                let rendered = format_web_failure(kind, contention);
                assert_eq!(
                    rendered.as_ref(),
                    "Another tab or a closing page is still releasing this browser's storage. Wait a moment and try again."
                );
                for jargon in [
                    "createSyncAccessHandle",
                    "FileSystemFileHandle",
                    "NoModificationAllowedError",
                    "OPFS",
                    "VFS",
                ] {
                    assert!(
                        !rendered.contains(jargon),
                        "leaked internal jargon {jargon:?} in {rendered:?}"
                    );
                }
            }
        }

        let ja_busy = rust_i18n::t!("web.storage_busy", locale = "ja");
        assert_eq!(
            ja_busy,
            "別のタブまたは前回の読み込みがこのブラウザのデータを閉じています。少し待ってから再試行してください。"
        );
        for jargon in [
            "createSyncAccessHandle",
            "FileSystemFileHandle",
            "NoModificationAllowedError",
            "OPFS",
        ] {
            assert!(!ja_busy.contains(jargon));
        }

        assert_eq!(
            format_web_failure(
                WebFailureKind::GuestLink,
                "This link is open in another tab."
            )
            .as_ref(),
            "This link is open in another tab."
        );
        assert_eq!(
            format_web_failure(
                WebFailureKind::OpenNotes,
                "the server answered with status 503"
            )
            .as_ref(),
            "Couldn't open your notes: the server answered with status 503."
        );
    }

    #[test]
    fn pending_sign_out_preserves_retry_target_and_share_link_url_ignores_query_strings() {
        let mut sign_out = PendingSignOut::default();
        assert!(!sign_out.is_active());
        assert_eq!(sign_out.account(), None);

        // Initial sign-out tears down the active account; if `Call::SignOut` fails,
        // `is_active()` stays true so `[再試行]` retries sign-out, and a retry
        // (`begin(None)`) keeps the original account ID for cleanup.
        sign_out.begin(Some("AAAAAAAAAAAAAAAAAAAAAA".to_owned()));
        assert!(sign_out.is_active());
        assert_eq!(sign_out.account(), Some("AAAAAAAAAAAAAAAAAAAAAA"));

        sign_out.begin(None);
        assert!(sign_out.is_active());
        assert_eq!(sign_out.account(), Some("AAAAAAAAAAAAAAAAAAAAAA"));

        assert_eq!(sign_out.finish().as_deref(), Some("AAAAAAAAAAAAAAAAAAAAAA"));
        assert!(!sign_out.is_active());
        assert_eq!(sign_out.account(), None);

        // Share-link retry preserves `#secret` even when query parameters exist
        // and the browser address bar stripped the fragment after first read.
        let mut pending_url = None;
        let initial =
            "https://app.refmd.io/s/AAAAAAAAAAAAAAAAAAAAAA/AQEBAQEBAQEBAQEBAQEBAQ?locale=ja#secret-key"
                .to_owned();
        assert_eq!(
            resolve_share_link_url(initial.clone(), &mut pending_url),
            initial
        );
        assert_eq!(
            resolve_share_link_url(
                "https://app.refmd.io/s/AAAAAAAAAAAAAAAAAAAAAA/AQEBAQEBAQEBAQEBAQEBAQ".to_owned(),
                &mut pending_url,
            ),
            initial
        );
        assert_eq!(
            resolve_share_link_url(
                "https://app.refmd.io/s/AAAAAAAAAAAAAAAAAAAAAA/AQEBAQEBAQEBAQEBAQEBAQ?locale=en"
                    .to_owned(),
                &mut pending_url,
            ),
            initial
        );
        // Different share-link path does not reuse an unrelated link's secret.
        let other =
            "https://app.refmd.io/s/AAAAAAAAAAAAAAAAAAAAAA/BBBBBBBBBBBBBBBBBBBBBB".to_owned();
        assert_eq!(
            resolve_share_link_url(other.clone(), &mut pending_url),
            other
        );
    }
}
