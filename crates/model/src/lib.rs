//! Shared domain DTOs, permission bitmasks, constants, base64url ID codecs,
//! and UTF-8 / filename utilities shared by `refmd-engine`, `refmd-web-api`,
//! and `app` (both Desktop and Web) without pulling in cryptography, storage,
//! or Web Worker RPC framing.

pub mod dto;
pub mod fuzzy;
pub mod theme_package;
pub mod util;

pub use dto::*;
pub use theme_package::*;
pub use util::*;

/// Embedded AI coding agent skill (`SKILL.md`) shared by the CLI and desktop app.
pub const AGENT_SKILL_MD: &str = include_str!("../assets/SKILL.md");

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
}
