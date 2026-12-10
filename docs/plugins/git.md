# Git Synchronization Plugin

The official Git plugin, `org.refmd.git`, synchronizes the Markdown documents
of a workspace with a branch of a Git repository over HTTPS (requirement
F-EXT-3). It runs inside the client like any plugin ([Plugins](../plugins.md)),
so a repository receives plaintext only from devices on which a user has
granted the plugin access to the documents and to the repository's server.

## 1. Capabilities

| Capability | Used for |
| --- | --- |
| `documents:read` | Reading the documents to commit |
| `documents:write` | Applying changes made in the repository |
| `credentials` | Keeping the repository's token or password on the device |
| `notifications` | Reporting conflicts, documents deleted in the repository, and failures |
| `network:{origin}` | Talking to the repository's server, such as `network:https://github.com` |

The manifest declares `network:user`, because the repository's server is the
user's choice. The user grants the origin of the repository URL, its scheme,
host, and port, which the configuration dialog shows ([Plugins](../plugins.md),
section 3). Granting it together with `documents:read` sends document
plaintext to that server (threat model, N13).

## 2. Configuration

The command **Git: Configure synchronization** (and the right-sidebar **Git**
panel) opens the configuration view for the active workspace, showing the
connection status, `HEAD` commit hash, tracked/excluded counts, synced files
list, and actions (**Sync now**, **Test connection**, **Save**, **Forget
secret**, **Re-export excluded notes**), with these fields:

| Field | Meaning |
| --- | --- |
| Repository URL | An `https://` URL without credentials, such as `https://github.com/team/notes.git` |
| Branch | The branch to synchronize; created if it does not exist. Default `main` |
| Folder | A folder of the repository that holds the workspace, such as `docs/notes`; empty for the whole repository |
| User name | Sent with the secret in HTTP Basic authentication; empty to send the secret as a bearer token |
| Token or password | Kept on the device with `credentials.set` under the name `workspace:{workspace}` |

The repository URL, branch, folder, and user name are kept in the workspace's
plugin data, so every member's device synchronizes with the same repository.
The secret stays on the device where it was entered. Changing the repository,
branch, or folder starts synchronization afresh.

Device settings, given to the plugin on activation, can set the commit author
and repositories for workspaces whose plugin data has none:

```json
{
  "author_name": "Ada Lovelace",
  "author_email": "ada@example.com",
  "workspaces": {
    "<workspace>": { "url": "https://example.com/team/notes.git", "branch": "main", "folder": "", "username": "ada" }
  }
}
```

Without an author, commits are made by `RefMD <refmd@localhost>`.

Common servers accept these credentials:

| Server | User name | Secret |
| --- | --- | --- |
| GitHub | The account name, or `x-access-token` | A personal access token with permission to write contents |
| GitLab | The account name, or `oauth2` | A personal or project access token with `write_repository` |
| Gitea, Forgejo | The account name | An access token or the password |
| Servers that accept bearer tokens | Empty | The token |

## 3. Synchronization

A synchronization runs when the user runs **Git: Synchronize** (also available
from the left-edge icon ribbon), clicks **Sync now** in the Git panel or
configuration dialog, and automatically every 15 minutes while the client is
open, for each workspace that has a repository configured.

1. The plugin asks the server for the branch's commit and reads the
   workspace's Markdown documents.
2. If neither has changed since the last synchronization, it stops.
3. Otherwise it fetches the branch's commit, with the history back to the last
   synchronized commit, and decides the content of each document file:
   - a file changed on one side takes that side's content;
   - a file changed on both sides is merged line by line against the last
     synchronized content. Changes to different lines are combined.
     Overlapping changes keep both versions between conflict markers, and the
     user is notified:

     ```
     <<<<<<< RefMD
     the line as edited in RefMD
     =======
     the line as edited in Git
     >>>>>>> Git
     ```
4. If the repository needs to change, the plugin commits the new files on top
   of the branch's commit, with the message `Synchronize from RefMD`, and pushes
   it. If the branch moved meanwhile, the synchronization starts over, up to
   three times.
5. It then applies the repository's changes to the documents, editing only the
   changed part of each text, and records the new state.

Only documents of the workspace's own Markdown type are synchronized, not
documents of plugin-defined types. Files in the folder that are not Markdown
files, and everything outside the folder, are kept as they are.

### 3.1 Creations, moves, and deletions

| Change | Result |
| --- | --- |
| A document is created in RefMD | Its file is added |
| A Markdown file is added in the repository | A document is created with the file name's title, in folders with the titles of the file's folders, which are created as needed |
| A document is renamed or moved in RefMD | Its file is moved to the new path |
| A file is moved in the repository without changes | The document follows it |
| A file is moved and changed in the repository | It is treated as a deletion and an addition |
| A document is deleted or moved to the trash in RefMD | Its file is deleted |
| A file is deleted in the repository | The document is kept, is no longer synchronized, and the user is notified. **Re-export excluded notes** in the panel/dialog synchronizes such documents again |
| A document deleted in RefMD whose file was changed in the repository | The changed file is kept and becomes a new document |
| A document and a file added on both sides at the same path | Linked if their contents are equal; otherwise the document is exported under a numbered name |

By design, the plugin leaves documents in place when their files are deleted in
Git rather than moving them to the trash. On a client
that does not provide folders (`folders.list`), new files become documents at
the top of the workspace and keep their paths in the repository.

### 3.2 State

The workspace's plugin data records, besides the configuration, the last
synchronized commit and its time, and for each document file its path, its
blob identifier, its document, and the document's location. It records no
document text: the content of the last synchronized version, which a merge
needs, is fetched from the repository.

## 4. File Names

A document's file path is its folder titles and its title, each encoded as a
file name, joined by `/`, with the extension `.md`, inside the configured
folder.

- These characters are written as `%` followed by the two hexadecimal digits of
  each of their UTF-8 bytes: `%`, `/`, `\`, `<`, `>`, `:`, `"`, `|`, `?`, `*`,
  and control characters. `Q&A?` becomes `Q&A%3F.md`.
- So are a leading `.`, which would hide the file or form `.git`, and a
  trailing `.` or space, which Windows drops.
- In names that Windows reserves for devices (`CON`, `PRN`, `AUX`, `NUL`,
  `COM1` to `COM9`, and `LPT1` to `LPT9`, with or without an extension), the
  last character of the reserved part is written the same way: `CON` becomes
  `CO%4E.md`.
- An empty title is written as `Untitled`.
- A name longer than 255 bytes is shortened and ends with `~` and eight
  hexadecimal digits of a hash of the full title.
- When two documents would have the same path, compared without regard to
  case because macOS and Windows file systems usually ignore it, the one
  synchronized later gets ` (2)`, ` (3)`, and so on before the extension.

A file added in the repository becomes a document if its name ends with `.md`
or `.markdown`, in any case, and its content is UTF-8. Its title is the name
without the extension, with `%` escapes decoded.

## 5. Git Support

- The plugin speaks the smart HTTP protocol: protocol version 2 when the server
  offers it, and the original protocol otherwise. It fetches only the history it
  needs, with `deepen 1` or `deepen-since`, and reads packfiles with offset and
  reference deltas.
- It pushes packfiles without deltas and checks the server's status report.
- Repositories with SHA-256 object identifiers are not supported, and the
  plugin reports so. So are Git LFS pointers, which are synchronized as the text
  of the pointer files.
- Line endings, file modes, symbolic links, and submodule entries are kept as
  they are.
- Commits are dated with the client's clock (`time.now`), or, on a client
  without one, with the time in the server's `Date` header.

## 6. Limits

Plugins run within the limits of [Plugins](../plugins.md), section 7. Waiting
for the server does not count against the CPU time limit. A synchronization
holds the fetched objects in memory, so repositories whose
history since the last synchronization exceeds about 50 MB may exceed the
memory limit, and a workspace synchronizes at most about 9,000 documents within
the limit of host calls per request.
