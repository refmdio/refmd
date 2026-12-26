//! Starter tutorial documents created in the initial personal workspace when
//! a user creates a new account.

use refmd_protocol::wire::{Id, Timestamp};

use crate::Engine;
use crate::Error;
use crate::document::KIND_MARKDOWN;

mod content;
use content::{EN_GUIDE, EN_WELCOME, JA_GUIDE, JA_WELCOME};

fn is_japanese(language: Option<&str>) -> bool {
    language
        .map(str::trim)
        .and_then(|tag| tag.split(['-', '_']).next())
        .is_some_and(|primary| primary.eq_ignore_ascii_case("ja"))
}

/// Seeds the starter tutorial documents in `workspace` for a newly created
/// account, localized to `language` (Japanese for `ja*`, English otherwise).
/// Returns the resource identifier of the primary welcome document.
pub fn seed_starter_documents(
    engine: &mut Engine,
    workspace: Id,
    language: Option<&str>,
    created: Timestamp,
) -> Result<Id, Error> {
    let (welcome, guide) = if is_japanese(language) {
        (&JA_WELCOME, &JA_GUIDE)
    } else {
        (&EN_WELCOME, &EN_GUIDE)
    };

    // Create the guide first so the welcome note has a newer timestamp and
    // appears ready alongside its target link/embed.
    let guide_id = engine.create_document(workspace, guide.title, KIND_MARKDOWN, None, created)?;
    engine.edit_document(workspace, guide_id, created, |doc| {
        doc.replace_body(guide.body)?;
        Ok(())
    })?;

    let welcome_id = engine.create_document(
        workspace,
        welcome.title,
        KIND_MARKDOWN,
        None,
        created.saturating_add(1),
    )?;
    engine.edit_document(workspace, welcome_id, created.saturating_add(1), |doc| {
        doc.replace_body(welcome.body)?;
        Ok(())
    })?;

    Ok(welcome_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{DatabaseKey, Store};

    #[test]
    fn seeds_japanese_and_english_starter_documents() {
        for (lang, expected_welcome, expected_guide) in [
            (Some("ja"), "ようこそ RefMD へ", "Markdown 記法ガイド"),
            (Some("ja-JP"), "ようこそ RefMD へ", "Markdown 記法ガイド"),
            (Some("en"), "Welcome to RefMD", "Markdown Guide"),
            (None, "Welcome to RefMD", "Markdown Guide"),
        ] {
            let mut engine =
                Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                    .unwrap();
            engine.create_account(1).unwrap();
            let workspace = engine.create_workspace("Personal", 2).unwrap();
            let welcome_id = seed_starter_documents(&mut engine, workspace, lang, 10).unwrap();

            let docs = engine.documents(workspace).unwrap();
            assert_eq!(docs.len(), 2);
            let welcome = docs.iter().find(|d| d.resource == welcome_id).unwrap();
            assert_eq!(welcome.title, expected_welcome);
            assert!(docs.iter().any(|d| d.title == expected_guide));

            let body = engine.document_text(workspace, welcome_id).unwrap();
            assert!(body.contains(expected_guide));
            assert!(body.contains("![["));

            // Syncing the queued workspace + starter documents to a server
            // must succeed cleanly in outbox order.
            let mut server = crate::testing::LocalServer::default();
            server.sync(&mut engine).unwrap();
            let synced_docs = engine.documents(workspace).unwrap();
            assert_eq!(synced_docs.len(), 2);
            let synced_body = engine.document_text(workspace, welcome_id).unwrap();
            assert_eq!(synced_body, body);
        }
    }
}
