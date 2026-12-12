//! Git objects with SHA-1 identifiers (gitformat-index, git-cat-file).

use std::collections::BTreeMap;
use std::fmt;

use sha1::{Digest, Sha1};

use crate::GitError;

/// A SHA-1 object identifier.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ObjectId(pub [u8; 20]);

impl ObjectId {
    /// The identifier that stands for no object, as in a push that creates a
    /// branch.
    pub const ZERO: Self = Self([0; 20]);

    /// Parses 40 hexadecimal digits.
    pub fn from_hex(text: &[u8]) -> Result<Self, GitError> {
        if text.len() != 40 {
            return Err(GitError::protocol("invalid object identifier"));
        }
        let mut bytes = [0; 20];
        for (index, pair) in text.chunks(2).enumerate() {
            let digit = |byte: u8| {
                (byte as char)
                    .to_digit(16)
                    .ok_or_else(|| GitError::protocol("invalid object identifier"))
            };
            bytes[index] = (digit(pair[0])? * 16 + digit(pair[1])?) as u8;
        }
        Ok(Self(bytes))
    }

    pub fn to_hex(&self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    pub fn is_zero(&self) -> bool {
        *self == Self::ZERO
    }
}

impl fmt::Debug for ObjectId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.to_hex())
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.to_hex())
    }
}

/// The kind of an object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Commit,
    Tree,
    Blob,
    Tag,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Tree => "tree",
            Self::Blob => "blob",
            Self::Tag => "tag",
        }
    }

    /// The type number in a packfile.
    pub fn pack_type(self) -> u8 {
        match self {
            Self::Commit => 1,
            Self::Tree => 2,
            Self::Blob => 3,
            Self::Tag => 4,
        }
    }

    pub fn from_pack_type(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Commit),
            2 => Some(Self::Tree),
            3 => Some(Self::Blob),
            4 => Some(Self::Tag),
            _ => None,
        }
    }
}

/// An object's kind and content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    pub kind: Kind,
    pub data: Vec<u8>,
}

impl Object {
    pub fn new(kind: Kind, data: Vec<u8>) -> Self {
        Self { kind, data }
    }

    /// The object's identifier: SHA-1 over its header and content.
    pub fn id(&self) -> ObjectId {
        hash(self.kind, &self.data)
    }
}

/// The identifier of an object of `kind` with content `data`.
pub fn hash(kind: Kind, data: &[u8]) -> ObjectId {
    let mut hasher = Sha1::new();
    hasher.update(format!("{} {}\0", kind.name(), data.len()).as_bytes());
    hasher.update(data);
    ObjectId(hasher.finalize().into())
}

/// Objects by identifier.
pub type Store = BTreeMap<ObjectId, Object>;

/// A file mode in a tree.
pub const MODE_FILE: &str = "100644";
pub const MODE_TREE: &str = "40000";

/// An entry of a tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    pub mode: String,
    pub name: String,
    pub id: ObjectId,
}

impl TreeEntry {
    pub fn is_tree(&self) -> bool {
        self.mode == MODE_TREE
    }
}

/// Parses the content of a tree object.
pub fn parse_tree(data: &[u8]) -> Result<Vec<TreeEntry>, GitError> {
    let mut entries = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let space = rest
            .iter()
            .position(|byte| *byte == b' ')
            .ok_or_else(|| GitError::corrupt("tree entry without mode"))?;
        let mode = std::str::from_utf8(&rest[..space])
            .map_err(|_| GitError::corrupt("tree mode"))?
            .to_owned();
        rest = &rest[space + 1..];
        let nul = rest
            .iter()
            .position(|byte| *byte == 0)
            .ok_or_else(|| GitError::corrupt("tree entry without name"))?;
        let name = String::from_utf8(rest[..nul].to_vec())
            .map_err(|_| GitError::corrupt("tree entry name is not UTF-8"))?;
        rest = &rest[nul + 1..];
        if rest.len() < 20 {
            return Err(GitError::corrupt("truncated tree entry"));
        }
        let id = ObjectId(rest[..20].try_into().expect("20 bytes"));
        rest = &rest[20..];
        entries.push(TreeEntry { mode, name, id });
    }
    Ok(entries)
}

/// Encodes tree entries in Git's order: by name, comparing a tree's name as if
/// it ended with `/`.
pub fn encode_tree(entries: &[TreeEntry]) -> Vec<u8> {
    let mut sorted: Vec<&TreeEntry> = entries.iter().collect();
    let key = |entry: &TreeEntry| {
        let mut key = entry.name.as_bytes().to_vec();
        if entry.is_tree() {
            key.push(b'/');
        }
        key
    };
    sorted.sort_by_key(|entry| key(entry));
    let mut out = Vec::new();
    for entry in sorted {
        out.extend_from_slice(entry.mode.as_bytes());
        out.push(b' ');
        out.extend_from_slice(entry.name.as_bytes());
        out.push(0);
        out.extend_from_slice(&entry.id.0);
    }
    out
}

/// The parts of a commit that synchronization needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub tree: ObjectId,
    pub parents: Vec<ObjectId>,
    /// The committer time, in seconds since the Unix epoch.
    pub time: i64,
    /// Author display name.
    pub author: String,
    /// First line of the commit message.
    pub subject: String,
}

/// Parses the headers and subject line of a commit object.
pub fn parse_commit(data: &[u8]) -> Result<Commit, GitError> {
    let mut tree = None;
    let mut parents = Vec::new();
    let mut time = 0;
    let mut author = String::new();
    let mut subject = String::new();
    let mut in_body = false;
    for line in data.split(|byte| *byte == b'\n') {
        if in_body {
            let text = String::from_utf8_lossy(line).trim().to_owned();
            if !text.is_empty() {
                subject = text;
                break;
            }
            continue;
        }
        if line.is_empty() {
            in_body = true;
            continue;
        }
        if let Some(id) = line.strip_prefix(b"tree ") {
            tree = Some(ObjectId::from_hex(id)?);
        } else if let Some(id) = line.strip_prefix(b"parent ") {
            parents.push(ObjectId::from_hex(id)?);
        } else if let Some(signature) = line.strip_prefix(b"author ") {
            author = signature_name(signature);
        } else if let Some(signature) = line.strip_prefix(b"committer ") {
            time = signature_time(signature).unwrap_or(0);
            if author.is_empty() {
                author = signature_name(signature);
            }
        }
    }
    Ok(Commit {
        tree: tree.ok_or_else(|| GitError::corrupt("commit without tree"))?,
        parents,
        time,
        author,
        subject,
    })
}

fn signature_name(signature: &[u8]) -> String {
    let text = String::from_utf8_lossy(signature);
    text.split('<').next().unwrap_or("").trim().to_owned()
}

/// The time of a signature `Name <email> 1700000000 +0900`.
fn signature_time(signature: &[u8]) -> Option<i64> {
    let text = std::str::from_utf8(signature).ok()?;
    let after_email = &text[text.rfind('>')? + 1..];
    after_email.split_whitespace().next()?.parse().ok()
}

/// A person and time for a new commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub name: String,
    pub email: String,
    /// Seconds since the Unix epoch.
    pub time: i64,
}

impl Signature {
    fn encode(&self) -> String {
        let clean = |text: &str| text.replace(['<', '>', '\n'], "");
        format!(
            "{} <{}> {} +0000",
            clean(&self.name),
            clean(&self.email),
            self.time
        )
    }
}

/// Encodes a commit object.
pub fn encode_commit(
    tree: ObjectId,
    parents: &[ObjectId],
    author: &Signature,
    message: &str,
) -> Vec<u8> {
    let mut out = format!("tree {tree}\n");
    for parent in parents {
        out.push_str(&format!("parent {parent}\n"));
    }
    out.push_str(&format!(
        "author {}\ncommitter {}\n\n{message}",
        author.encode(),
        author.encode()
    ));
    if !message.ends_with('\n') {
        out.push('\n');
    }
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_match_git() {
        // `printf 'hello\n' | git hash-object --stdin`
        assert_eq!(
            hash(Kind::Blob, b"hello\n").to_hex(),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
        // The empty tree.
        assert_eq!(
            hash(Kind::Tree, b"").to_hex(),
            "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
        );
        let id = ObjectId::from_hex(b"ce013625030ba8dba906f756967f9e9ca394464a").unwrap();
        assert_eq!(id, hash(Kind::Blob, b"hello\n"));
        assert!(ObjectId::from_hex(b"zz013625030ba8dba906f756967f9e9ca394464a").is_err());
    }

    #[test]
    fn trees_sort_subtrees_as_if_they_ended_with_a_slash() {
        let blob = hash(Kind::Blob, b"x");
        let entries = vec![
            TreeEntry {
                mode: MODE_TREE.into(),
                name: "a".into(),
                id: hash(Kind::Tree, b""),
            },
            TreeEntry {
                mode: MODE_FILE.into(),
                name: "a.md".into(),
                id: blob,
            },
            TreeEntry {
                mode: MODE_FILE.into(),
                name: "a-b".into(),
                id: blob,
            },
        ];
        let encoded = encode_tree(&entries);
        let names: Vec<String> = parse_tree(&encoded)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        // "a-b" < "a.md" < "a/" in byte order.
        assert_eq!(names, ["a-b", "a.md", "a"]);
    }

    #[test]
    fn commits_round_trip_their_headers() {
        let tree = hash(Kind::Tree, b"");
        let parent = hash(Kind::Blob, b"parent");
        let author = Signature {
            name: "Ada <x>".into(),
            email: "ada@example.com".into(),
            time: 1_700_000_000,
        };
        let data = encode_commit(tree, &[parent], &author, "Sync");
        let text = String::from_utf8(data.clone()).unwrap();
        assert!(text.contains("author Ada x <ada@example.com> 1700000000 +0000\n"));
        let commit = parse_commit(&data).unwrap();
        assert_eq!(
            commit,
            Commit {
                tree,
                parents: vec![parent],
                time: 1_700_000_000,
                author: "Ada x".into(),
                subject: "Sync".into(),
            }
        );
    }
}
