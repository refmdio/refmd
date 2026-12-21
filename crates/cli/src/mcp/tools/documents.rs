//! Document, folder, and trash mutation/read MCP tools.

use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};
use refmd_engine::{DocumentSummary, Id};
use serde_json::{Map, Value, json};

use super::{Arguments, Output, Runner, text};
use crate::commands::{self, now};
use crate::error::CliError;
use crate::mcp::access::Action;
use crate::mcp::items;
use crate::path::{self, Path, Segment};

impl Runner<'_> {
    pub(super) fn read(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let documents = engine.documents(workspace)?;
        let text_body = engine.document_text(workspace, item.resource)?;
        let mut metadata = items::describe(&engine, workspace, &documents, &item);
        metadata["characters"] = json!(text_body.chars().count());
        Ok(Output {
            content: vec![text(&metadata.to_string()), text(&text_body)],
            structured: Some(json!({ "document": metadata, "text": text_body })),
            presence: Some((workspace, item.resource, 0, 0)),
            updated_uri: None,
        })
    }

    pub(super) fn create_document(
        &mut self,
        arguments: &Arguments<'_>,
    ) -> Result<Output, CliError> {
        let target = arguments.string("path")?;
        let text = arguments.optional_string("text")?.unwrap_or_default();
        let doc_type = arguments.optional_string("type")?;
        let kind = doc_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(KIND_MARKDOWN);
        if kind == KIND_FOLDER {
            return Err(CliError::usage("use create_folder to create a folder"));
        }
        let create_folders = arguments.boolean("create_folders", false)?;
        let parsed = Path::parse(&target)?;
        let (workspace, resource, head) = {
            let mut engine = self.remote.lock()?;
            let workspace = items::visible_workspace(&engine, self.access, &parsed, &target)?;
            items::check(&engine, self.access, workspace, None, Action::Edit, &target)?;
            let anchored = items::anchored(&parsed, workspace);
            self.check_shared_place(&engine, workspace, &anchored, &target)?;
            let (workspace, parent, last) =
                commands::parent_of(&mut engine, &anchored, create_folders)?;
            let documents = engine.documents(workspace)?;
            if path::find_child(&documents, parent, last)?.is_some() {
                return Err(CliError::usage(format!(
                    "{target} already exists; use edit_document or replace_document to change it"
                )));
            }
            let Segment::Title(title) = last else {
                return Err(CliError::usage(
                    "give the new document's title, not an identifier",
                ));
            };
            let resource = engine.create_document(workspace, title, kind, parent, now())?;
            engine.set_document_text(workspace, resource, &text, now())?;
            (workspace, resource, text.chars().count())
        };
        Ok(self
            .changed(workspace, resource, Map::new())?
            .with_presence(workspace, resource, 0, head))
    }

    pub(super) fn edit(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let edits = match arguments.0.get("edits") {
            Some(Value::Array(edits)) if !edits.is_empty() => edits,
            _ => return Err(CliError::usage("`edits` must list at least one edit")),
        };
        let (workspace, resource, anchor, head) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Edit)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            let mut text = engine.document_text(workspace, item.resource)?;
            let mut last_range = (0usize, 0usize);
            for (index, edit) in edits.iter().enumerate() {
                let number = index + 1;
                let (Some(old), Some(new)) = (
                    edit.get("old_text").and_then(Value::as_str),
                    edit.get("new_text").and_then(Value::as_str),
                ) else {
                    return Err(CliError::usage(format!(
                        "edit {number} needs the strings `old_text` and `new_text`"
                    )));
                };
                if old.is_empty() {
                    return Err(CliError::usage(format!(
                        "edit {number} has an empty `old_text`"
                    )));
                }
                let found: Vec<usize> = text
                    .match_indices(old)
                    .map(|(position, _)| position)
                    .collect();
                match found.as_slice() {
                    [position] => {
                        let start_chars = text[..*position].chars().count();
                        let end_chars = start_chars + new.chars().count();
                        text.replace_range(*position..position + old.len(), new);
                        last_range = (start_chars, end_chars);
                    }
                    [] => {
                        return Err(CliError::usage(format!(
                            "edit {number}: `old_text` does not occur in the document; read it again and copy \
                             the text exactly; no edit was applied"
                        )));
                    }
                    several => {
                        return Err(CliError::usage(format!(
                            "edit {number}: `old_text` occurs {} times; include more surrounding text; no \
                             edit was applied",
                            several.len()
                        )));
                    }
                }
            }
            engine.set_document_text(workspace, item.resource, &text, now())?;
            (workspace, item.resource, last_range.0, last_range.1)
        };
        let mut extra = Map::new();
        extra.insert("edits".into(), json!(edits.len()));
        Ok(self
            .changed(workspace, resource, extra)?
            .with_presence(workspace, resource, anchor, head))
    }

    pub(super) fn replace(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let text = arguments.string("text")?;
        let (workspace, resource, changed, head) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Edit)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            let changed = engine.set_document_text(workspace, item.resource, &text, now())?;
            (workspace, item.resource, changed, text.chars().count())
        };
        let mut extra = Map::new();
        extra.insert("changed".into(), json!(changed));
        Ok(self
            .changed(workspace, resource, extra)?
            .with_presence(workspace, resource, 0, head))
    }

    pub(super) fn create_folder(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let target = arguments.string("path")?;
        let create_folders = arguments.boolean("create_folders", false)?;
        let parsed = Path::parse(&target)?;
        let (workspace, folder) = {
            let mut engine = self.remote.lock()?;
            let workspace = items::visible_workspace(&engine, self.access, &parsed, &target)?;
            items::check(&engine, self.access, workspace, None, Action::Edit, &target)?;
            let anchored = items::anchored(&parsed, workspace);
            self.check_shared_place(&engine, workspace, &anchored, &target)?;
            let (workspace, parent, last) =
                commands::parent_of(&mut engine, &anchored, create_folders)?;
            let documents = engine.documents(workspace)?;
            let folder = match path::find_child(&documents, parent, last)? {
                Some(item) if item.kind == KIND_FOLDER && create_folders => item.resource,
                Some(_) => return Err(CliError::usage(format!("{target} already exists"))),
                None => {
                    let Segment::Title(title) = last else {
                        return Err(CliError::usage(
                            "give the new folder's title, not an identifier",
                        ));
                    };
                    engine.create_document(workspace, title, KIND_FOLDER, parent, now())?
                }
            };
            (workspace, folder)
        };
        self.changed(workspace, folder, Map::new())
    }

    pub(super) fn move_item(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("item")?;
        let destination = arguments.optional_string("destination")?;
        let (workspace, resource) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) = items::item(&engine, self.access, &reference, Action::Edit)?;
            let parent = match &destination {
                None => None,
                Some(destination) => {
                    let (target, parent) =
                        items::folder(&engine, self.access, destination, Action::Edit)?;
                    if target != workspace {
                        return Err(CliError::usage("items move only within their workspace"));
                    }
                    let documents = engine.documents(workspace)?;
                    let level = items::shared_by(&engine, workspace, &documents, parent);
                    self.access.check_shared(level, destination)?;
                    parent
                }
            };
            engine.move_document(workspace, item.resource, parent, now())?;
            (workspace, item.resource)
        };
        self.changed(workspace, resource, Map::new())
    }

    pub(super) fn rename(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("item")?;
        let title = arguments.string("title")?;
        if title.trim().is_empty() {
            return Err(CliError::usage("`title` is empty"));
        }
        let (workspace, resource) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) = items::item(&engine, self.access, &reference, Action::Edit)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            engine.rename_document(workspace, item.resource, &title, now())?;
            (workspace, item.resource)
        };
        self.changed(workspace, resource, Map::new())
    }

    pub(super) fn trash(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("item")?;
        let (workspace, item) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item): (Id, DocumentSummary) =
                items::item(&engine, self.access, &reference, Action::Delete)?;
            engine.trash_document(workspace, item.resource, now())?;
            (workspace, item)
        };
        let mut extra = Map::new();
        extra.insert("trashed".into(), json!(true));
        if item.kind == KIND_FOLDER {
            extra.insert("folder".into(), json!(true));
        }
        self.changed(workspace, item.resource, extra)
    }

    pub(super) fn list_trash(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let engine = self.remote.lock()?;
        let workspaces: Vec<Id> = match arguments.optional_string("workspace")? {
            Some(ws) => vec![items::workspace(&engine, self.access, &ws, Action::Read)?],
            None => self
                .access
                .workspaces(&engine)?
                .into_iter()
                .map(|s| s.workspace)
                .collect(),
        };
        let mut trashed = Vec::new();
        for workspace in workspaces {
            let all = engine.all_documents(workspace)?;
            for item in engine.trashed_documents(workspace)? {
                if !self.access.sees_item(workspace, item.resource) {
                    continue;
                }
                let mut value = items::describe(&engine, workspace, &all, &item);
                value["trashed"] = json!(item.trashed);
                trashed.push(value);
            }
        }
        Ok(Output::data(json!({ "items": trashed })))
    }

    pub(super) fn restore_from_trash(
        &mut self,
        arguments: &Arguments<'_>,
    ) -> Result<Output, CliError> {
        let reference = arguments.string("item")?;
        let (workspace, resource) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) = if let Some((workspace, id)) = items::parse_uri(&reference) {
                items::check(
                    &engine,
                    self.access,
                    workspace,
                    Some(id),
                    Action::Edit,
                    &reference,
                )?;
                let found = engine
                    .trashed_documents(workspace)?
                    .into_iter()
                    .find(|item| item.resource == id)
                    .ok_or_else(|| {
                        CliError::not_found(format!("{reference} is not in the trash"))
                    })?;
                (workspace, found)
            } else {
                let parsed = Path::parse(&reference)?;
                let workspace =
                    items::visible_workspace(&engine, self.access, &parsed, &reference)?;
                items::check(
                    &engine,
                    self.access,
                    workspace,
                    None,
                    Action::Read,
                    &reference,
                )?;
                match path::resolve_with_trash(&engine, &items::anchored(&parsed, workspace))? {
                    path::Target::Item { workspace, item } => {
                        items::check(
                            &engine,
                            self.access,
                            workspace,
                            Some(item.resource),
                            Action::Edit,
                            &reference,
                        )?;
                        (workspace, item)
                    }
                    path::Target::Workspace(_) => {
                        return Err(CliError::usage(format!(
                            "{reference} is a workspace; give a trashed document or folder"
                        )));
                    }
                }
            };
            if item.trashed.is_none() {
                return Err(CliError::usage(format!(
                    "{reference} is not in the trash itself; restore the folder that is"
                )));
            }
            let all_docs = engine.all_documents(workspace)?;
            let level = items::shared_by(&engine, workspace, &all_docs, Some(item.resource));
            self.access.check_shared(level, &reference)?;
            engine.restore_document(workspace, item.resource, now())?;
            (workspace, item.resource)
        };
        let mut extra = Map::new();
        extra.insert("restored".into(), json!(true));
        self.changed(workspace, resource, extra)
    }
}
