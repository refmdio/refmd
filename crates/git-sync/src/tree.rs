//! Reading the files of a folder from fetched trees and writing new trees.

use std::collections::BTreeMap;

use crate::GitError;
use crate::object::{self, Kind, Object, ObjectId, Store, TreeEntry};

/// A file: its mode and blob identifier.
pub type File = (String, ObjectId);

/// The files under `folder` of the tree `root`, by path inside the folder.
/// Submodules and symbolic links are kept as entries like files.
pub fn files(
    store: &Store,
    root: ObjectId,
    folder: &str,
) -> Result<BTreeMap<String, File>, GitError> {
    let mut tree = root;
    for part in folder.split('/').filter(|part| !part.is_empty()) {
        match entries(store, tree)?
            .into_iter()
            .find(|entry| entry.name == part && entry.is_tree())
        {
            Some(entry) => tree = entry.id,
            None => return Ok(BTreeMap::new()),
        }
    }
    let mut out = BTreeMap::new();
    collect(store, tree, "", &mut out)?;
    Ok(out)
}

fn collect(
    store: &Store,
    tree: ObjectId,
    prefix: &str,
    out: &mut BTreeMap<String, File>,
) -> Result<(), GitError> {
    for entry in entries(store, tree)? {
        let path = format!("{prefix}{}", entry.name);
        if entry.is_tree() {
            collect(store, entry.id, &format!("{path}/"), out)?;
        } else {
            out.insert(path, (entry.mode, entry.id));
        }
    }
    Ok(())
}

fn entries(store: &Store, tree: ObjectId) -> Result<Vec<TreeEntry>, GitError> {
    let object = store.get(&tree).ok_or_else(|| {
        GitError::corrupt(format!("tree {tree} missing from the fetched objects"))
    })?;
    if object.kind != Kind::Tree {
        return Err(GitError::corrupt("expected a tree"));
    }
    object::parse_tree(&object.data)
}

/// Writes the trees for `files` under `folder`, keeping everything outside
/// the folder from `root` (or nothing, for a repository without commits), and
/// returns the new root tree. New tree objects are added to `created`.
pub fn write(
    store: &Store,
    root: Option<ObjectId>,
    folder: &str,
    files: &BTreeMap<String, File>,
    created: &mut Vec<Object>,
) -> Result<ObjectId, GitError> {
    let parts: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
    let folder_tree = write_files(files, created);
    splice(store, root, &parts, folder_tree, created)
}

/// Replaces the tree at `parts` below `tree` with `replacement`, creating
/// missing trees and dropping trees left empty.
fn splice(
    store: &Store,
    tree: Option<ObjectId>,
    parts: &[&str],
    replacement: Option<ObjectId>,
    created: &mut Vec<Object>,
) -> Result<ObjectId, GitError> {
    let Some((first, rest)) = parts.split_first() else {
        return Ok(replacement.unwrap_or_else(|| add(created, Kind::Tree, Vec::new())));
    };
    let mut current = match tree {
        Some(tree) => entries(store, tree)?,
        None => Vec::new(),
    };
    let existing = current
        .iter()
        .position(|entry| entry.name == *first && entry.is_tree());
    let child = existing.map(|index| current[index].id);
    let new_child = if rest.is_empty() {
        replacement
    } else {
        let id = splice(store, child, rest, replacement, created)?;
        let empty = object::hash(Kind::Tree, &[]);
        (id != empty).then_some(id)
    };
    current.retain(|entry| entry.name != *first);
    if let Some(id) = new_child {
        current.push(TreeEntry {
            mode: object::MODE_TREE.into(),
            name: (*first).to_owned(),
            id,
        });
    }
    Ok(add(created, Kind::Tree, object::encode_tree(&current)))
}

/// Writes nested trees for files by path; `None` when there are no files.
fn write_files(files: &BTreeMap<String, File>, created: &mut Vec<Object>) -> Option<ObjectId> {
    if files.is_empty() {
        return None;
    }
    let mut here = Vec::new();
    let mut below: BTreeMap<&str, BTreeMap<String, File>> = BTreeMap::new();
    for (path, file) in files {
        match path.split_once('/') {
            Some((directory, rest)) => {
                below
                    .entry(directory)
                    .or_default()
                    .insert(rest.to_owned(), file.clone());
            }
            None => here.push(TreeEntry {
                mode: file.0.clone(),
                name: path.clone(),
                id: file.1,
            }),
        }
    }
    for (directory, files) in below {
        if let Some(id) = write_files(&files, created) {
            here.push(TreeEntry {
                mode: object::MODE_TREE.into(),
                name: directory.to_owned(),
                id,
            });
        }
    }
    Some(add(created, Kind::Tree, object::encode_tree(&here)))
}

fn add(created: &mut Vec<Object>, kind: Kind, data: Vec<u8>) -> ObjectId {
    let object = Object::new(kind, data);
    let id = object.id();
    if !created.iter().any(|existing| existing.id() == id) {
        created.push(object);
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::MODE_FILE;

    fn store_of(objects: &[Object]) -> Store {
        objects
            .iter()
            .map(|object| (object.id(), object.clone()))
            .collect()
    }

    #[test]
    fn folders_are_replaced_and_the_rest_is_kept() {
        let readme = Object::new(Kind::Blob, b"readme".to_vec());
        let note = Object::new(Kind::Blob, b"note".to_vec());
        let mut created = Vec::new();
        let files_in_docs: BTreeMap<String, File> =
            [("a.md".to_owned(), (MODE_FILE.to_owned(), note.id()))].into();
        let root = write(&Store::new(), None, "docs", &files_in_docs, &mut created).unwrap();
        // Add a README beside the folder by hand.
        let mut store = store_of(&created);
        store.insert(readme.id(), readme.clone());
        store.insert(note.id(), note.clone());
        let mut entries = object::parse_tree(&store[&root].data).unwrap();
        entries.push(TreeEntry {
            mode: MODE_FILE.into(),
            name: "README".into(),
            id: readme.id(),
        });
        let with_readme = Object::new(Kind::Tree, object::encode_tree(&entries));
        store.insert(with_readme.id(), with_readme.clone());

        assert_eq!(
            files(&store, with_readme.id(), "docs").unwrap(),
            files_in_docs
        );
        let replaced: BTreeMap<String, File> =
            [("sub/b.md".to_owned(), (MODE_FILE.to_owned(), note.id()))].into();
        let mut created = Vec::new();
        let new_root = write(
            &store,
            Some(with_readme.id()),
            "docs",
            &replaced,
            &mut created,
        )
        .unwrap();
        let mut all = store.clone();
        all.extend(store_of(&created));
        assert_eq!(files(&all, new_root, "docs").unwrap(), replaced);
        let everything = files(&all, new_root, "").unwrap();
        assert!(everything.contains_key("README"));
        assert!(everything.contains_key("docs/sub/b.md"));

        // Removing every file drops the folder.
        let mut created = Vec::new();
        let emptied = write(&all, Some(new_root), "docs", &BTreeMap::new(), &mut created).unwrap();
        all.extend(store_of(&created));
        assert_eq!(
            files(&all, emptied, "").unwrap().keys().collect::<Vec<_>>(),
            ["README"]
        );
    }
}
