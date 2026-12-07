//! What the web client's engine does when the server cannot be reached
//! (requirement 2.4): which account it opens without the server's word, how
//! long it waits before connecting again, and what the browser going offline
//! or online does to an open connection. Kept apart from the browser so that
//! it is tested on every target.

use std::time::Duration;

use phoenix_channel_client::SocketStatus;
use refmd_protocol::wire::Id;

/// Delays between attempts to connect.
pub const RETRY_DELAYS: [Duration; 6] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

/// How long the session waits while the browser says it is offline before
/// trying anyway, in case the browser's word is wrong.
pub const OFFLINE_CHECK: Duration = Duration::from_secs(60);

/// The account to open when the server cannot say whose session this is:
/// only the one opened last, if this browser still holds it. Never falls back
/// to an unrelated local account, so signing out leaves no other user's data
/// accessible offline.
pub fn offline_account(local: &[Id], last: Option<Id>) -> Option<Id> {
    match last {
        Some(last) if local.contains(&last) => Some(last),
        _ => None,
    }
}

/// How long to wait before the next attempt to connect, after `attempt`
/// failed ones: none while the browser is offline, as its coming back
/// online wakes the session, up to [`OFFLINE_CHECK`].
pub fn retry_delay(attempt: usize, online: bool) -> Duration {
    if online {
        RETRY_DELAYS[attempt.min(RETRY_DELAYS.len() - 1)]
    } else {
        OFFLINE_CHECK
    }
}

/// What the browser's network going offline or online does to a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkChange {
    /// Drops the connection at once and reports the session offline, rather
    /// than wait for the socket to time out.
    Drop,
    /// Connects again at once, with the attempts counted afresh.
    Reconnect,
    /// Nothing to do.
    Ignore,
}

/// What the browser saying it is `online` does to a session whose socket is
/// `connected`.
pub fn network_change(online: bool, connected: bool) -> NetworkChange {
    match (online, connected) {
        (false, _) => NetworkChange::Drop,
        (true, false) => NetworkChange::Reconnect,
        (true, true) => NetworkChange::Ignore,
    }
}

/// Whether the socket stopped for good: closed, or disconnected with no
/// attempt to reconnect scheduled, as when the server ends the sign-in. The
/// session then connects again itself, which asks for a socket token and so
/// learns whether the user was signed out.
pub fn socket_gave_up(status: Option<&SocketStatus>) -> bool {
    matches!(
        status,
        None | Some(SocketStatus::Closed | SocketStatus::Disconnected)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_opened_account_opens_without_the_server() {
        let (a, b) = (Id([1; 16]), Id([2; 16]));
        assert_eq!(offline_account(&[a, b], Some(b)), Some(b));
        assert_eq!(offline_account(&[a], Some(a)), Some(a));
        assert_eq!(offline_account(&[a], None), None, "signed out or unknown");
        assert_eq!(
            offline_account(&[a], Some(b)),
            None,
            "never fall back to another account when the last one is gone"
        );
        assert_eq!(offline_account(&[a, b], None), None, "which one is unknown");
        assert_eq!(offline_account(&[], Some(a)), None);
    }

    #[test]
    fn retries_back_off_online_and_wait_for_the_network_offline() {
        assert_eq!(retry_delay(0, true), Duration::from_secs(1));
        assert_eq!(retry_delay(3, true), Duration::from_secs(10));
        assert_eq!(retry_delay(99, true), Duration::from_secs(60));
        assert_eq!(retry_delay(0, false), OFFLINE_CHECK);
    }

    #[test]
    fn a_socket_that_stopped_retrying_ends_the_connection() {
        assert!(socket_gave_up(None));
        assert!(socket_gave_up(Some(&SocketStatus::Closed)));
        assert!(socket_gave_up(Some(&SocketStatus::Disconnected)));
        assert!(!socket_gave_up(Some(&SocketStatus::WaitingToReconnect)));
        assert!(!socket_gave_up(Some(&SocketStatus::Connecting)));
        assert!(!socket_gave_up(Some(&SocketStatus::Connected)));
    }

    #[test]
    fn the_network_drops_or_wakes_the_connection() {
        assert_eq!(network_change(false, true), NetworkChange::Drop);
        assert_eq!(network_change(false, false), NetworkChange::Drop);
        assert_eq!(network_change(true, false), NetworkChange::Reconnect);
        assert_eq!(network_change(true, true), NetworkChange::Ignore);
    }
}
