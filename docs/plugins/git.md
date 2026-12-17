# Git Synchronization

Git synchronization is a built-in client feature (**Settings → Features → Git
synchronization**, implemented natively in `crates/git-sync` and
`crates/git-transport`) that synchronizes Markdown documents of a workspace
with a branch of a Git repository over HTTPS or SSH
([Requirements](../requirements.md), F-EXT-3). It runs inside the client—using
direct TLS 1.3 / SSHv2 on desktop and an on-demand WebAssembly worker over
RefMD's zero-knowledge tunnel relay on the web—so a repository receives
plaintext only from devices where a user has enabled and configured Git
synchronization for that workspace.

## 1. Access & Privacy Model

| Scope | Used for |
| --- | --- |
| Workspace documents | Reading Markdown documents to commit and applying changes pulled from the repository |
| Encrypted credentials | Keeping repository tokens, passwords, and SSH private keys encrypted under the account (`git_credentials` in `AccountPreferences`, synchronized end-to-end encrypted across the account's full devices) |
| Remote repository transport | Connecting directly (desktop) or through the zero-knowledge relay (web) to the configured Git host |

The repository URL, branch, folder, user name, pinned SSH host key fingerprint,
and selective target filters are stored in the workspace's encrypted data so
members synchronize against the same repository. Enabling Git synchronization
sends document plaintext to the configured Git server
([Threat Model](../security/threat-model.md), N13).

## 2. Configuration

Open **Settings → Features → Git synchronization** (or run **Git: Configure
synchronization** / click the Git ribbon button) to configure the active
workspace, inspect local pending changes without touching the network, review
recent sync history (up to 15 recorded runs, 10 shown in the UI), test the
connection, resolve conflicts, or run **Sync now**, **Pull**, **Push**,
**Forget secret**, and **Re-export excluded notes**:

| Field | Meaning |
| --- | --- |
| Repository URL | An `https://` URL without credentials (e.g. `https://github.com/team/notes.git`) or an SSH URL (`ssh://git@host/team/notes.git` or `git@host:team/notes.git`) |
| Branch | The branch to synchronize; created if it does not exist. Default `main` |
| Folder | A folder of the repository that holds the workspace, such as `docs/notes`; empty for the whole repository |
| User name | Sent with the secret in HTTP Basic authentication (empty sends the secret as a bearer token), or SSH user name |
| Token, password, or SSH key | Stored encrypted and synced E2EE across full devices; SSH keys (P-384 or Ed25519) can be generated in-app with one-click public key copy |
| Host key fingerprint | SSH host key `SHA256:...` fingerprint pinned on first use (TOFU) or configured explicitly in workspace settings |
| Included folders / documents | Optional selective sync filter limiting synchronization to chosen folders or notes |
| Author name / email | Optional commit author metadata (defaults to `RefMD <refmd@localhost>`) |

Changing the repository, branch, or folder starts synchronization afresh.

Common HTTPS servers accept these credentials:

| Server | User name | Secret |
| --- | --- | --- |
| GitHub | Account name or `x-access-token` | Personal access token with contents write permission |
| GitLab | Account name or `oauth2` | Personal or project access token with `write_repository` |
| Gitea, Forgejo | Account name | Access token or password |
| Bearer-token servers | Empty | Token |

## 3. Synchronization

Synchronization runs on explicit user action: **Git: Synchronize** (command
palette or ribbon) or **Sync now** / **Pull** / **Push** in **Settings →
Features → Git synchronization** (with an optional custom commit message). It
does not run on an automatic background timer.

1. The client fetches the remote branch's tip commit and compares it with the
   workspace's Markdown documents.
2. If neither side has changed since the last synchronization, it stops.
3. Otherwise it fetches commits back to the last synchronized commit and
   reconciles each document:
   - a file changed on one side takes that side's content (subject to
     `Both`, `PullOnly`, or `PushOnly` mode);
   - a file changed on both sides is merged line by line against the last
     synchronized content. Changes to different lines are combined; overlapping
     changes insert conflict markers and hold the push until resolved:

     ```
     <<<<<<< RefMD
     the line as edited in RefMD
     =======
     the line as edited in Git
     >>>>>>> Git
     ```

     The UI offers per-note conflict resolution (**Keep RefMD**, **Keep Git**,
     or **Open note**).
4. When pushing is allowed and the repository needs updates, the client commits
   the new tree on top of the branch's commit (using the custom message or
   `Synchronize from RefMD`) and pushes it, retrying up to three times if the
   remote branch moved concurrently.
5. Repository changes are applied to the corresponding RefMD documents in
   place, editing only the changed regions, and the new sync state is saved.

Only Markdown documents matching the configured scope are synchronized;
documents of plugin-defined types, non-Markdown files, and files outside the
configured folder are left untouched.

### 3.1 Creations, moves, and deletions

| Change | Result |
| --- | --- |
| A document is created in RefMD | Its file is added |
| A Markdown file is added in the repository | A document is created with the file name's title, creating folders as needed |
| A document is renamed or moved in RefMD | Its file is moved to the new path |
| A file is moved in the repository without changes | The document follows it |
| A file is moved and changed in the repository | Treated as a deletion and an addition |
| A document is deleted or moved to the trash in RefMD | Its file is deleted |
| A file is deleted in the repository | The document is kept, excluded from further sync, and reported. **Re-export excluded notes** re-includes such notes |
| A document deleted in RefMD whose file was changed in the repository | The changed file is kept and becomes a new document |
| A document and a file added on both sides at the same path | Linked if contents match; otherwise exported under a numbered name |

By design, deleting a file in Git leaves the RefMD note in place rather than
moving it to the trash.

### 3.2 State

The workspace's encrypted sync state records the configuration, the last
synchronized commit and timestamp, recent sync history, and for each tracked
document its path, blob identifier, document identifier, and location. No
document text is duplicated in sync state: three-way merge bases are fetched
from the repository.

## 4. File Names

A document's file path is its folder titles and title, each encoded as a file
name, joined by `/`, with the `.md` extension inside the configured folder:

- Characters `%`, `/`, `\`, `<`, `>`, `:`, `"`, `|`, `?`, `*`, and control
  characters are percent-encoded by UTF-8 byte (`Q&A?` → `Q&A%3F.md`).
- Leading `.` (avoiding hidden files and `.git`) and trailing `.` or space
  (dropped by Windows) are percent-encoded.
- Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`,
  `LPT1`–`LPT9`, with or without extension) percent-encode their last character
  (`CON` → `CO%4E.md`).
- An empty title becomes `Untitled`.
- Names longer than 255 bytes are shortened with `~` plus 8 hex digits of a
  hash of the full title.
- Case-insensitive path collisions receive ` (2)`, ` (3)`, and so on before the
  extension.

Repository files ending in `.md` or `.markdown` (any case) with valid UTF-8
content become RefMD documents with `%` escapes decoded.

## 5. Git Transport Support

- **HTTPS:** Smart HTTP protocol (v2 when offered, v1 fallback) with shallow
  fetches (`deepen 1` / `deepen-since`), offset/reference delta packfile
  decoding, and non-delta packfile pushes.
- **SSH:** Native SSHv2 (`crates/git-transport`) with Ed25519 and P-384 keys
  and pinned `SHA256:...` host key verification; works directly on desktop and
  over RefMD's zero-knowledge WebSocket-to-TCP relay on the web.
- **Unsupported features:** SHA-256 Git object repositories are rejected cleanly;
  Git LFS pointers are synchronized as their pointer text.
- Line endings, file modes, symbolic links, and submodule entries are preserved.
- Commits use the client clock (falling back to the server `Date` header).
