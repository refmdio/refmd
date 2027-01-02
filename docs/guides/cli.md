# Command-Line Client

`refmd` reads and changes workspaces from a terminal or a script. It is a
client like the desktop application: it keeps an encrypted local copy of the
account's workspaces ([Local Storage](../architecture/local-storage.md)), encrypts and signs every
change on the device, and synchronizes with the server
([Synchronization and Server API](../architecture/sync-protocol.md)). The server never receives
plaintext from it, except for documents published with `refmd publish`.

## 1. Setup

The command-line client is a device of its own, with its own database, keys,
and sign-in. It keeps them in its data directory:

| Platform | Default data directory |
| --- | --- |
| Linux | `~/.local/share/refmd-cli` |
| macOS | `~/Library/Application Support/refmd-cli` |
| Windows | `%LOCALAPPDATA%\refmd-cli` |

The database key is stored in the platform credential store under the service
`RefMD command line`. Where no credential store is available, such as on a
server without a Secret Service, it is stored in a file in the data directory
that only the user can read.

Signing in opens the server's sign-in page in the browser, through the OAuth
authorization code flow with PKCE. `--no-browser` prints the address instead of
opening it. The browser returns to a loopback address on the machine that runs
`refmd`, so on a remote machine, open the address in a browser on that machine,
or forward the port named in the address's `redirect_uri`, for example with
`ssh -L`.

```sh
refmd account create --server https://refmd.example   # a new account
refmd login --server https://refmd.example             # an existing account
```

`refmd account create` creates the account with the command-line client as
its first device and prints the recovery key once.

`refmd login` signs in to an existing account. If the command-line client is
not yet one of the account's devices, it is added in one of two ways
([Key Hierarchy](../architecture/crypto/key-hierarchy.md), section 2.5):

- **From another device.** `refmd login` asks to join the account, and every
  full device of the account that is online shows the request with seven
  emoji, which `refmd login` prints by name; the device is added once the user
  approves on one of them after checking that the emoji match, or after
  running `refmd device add` there. `refmd login` waits up to ten minutes for
  this.
- **With the recovery key.** `refmd login --recovery-key` reads the account's
  recovery key from standard input and adds the device with it.

The other device chooses whether to give the new device full access or limited
access to some workspaces. A device with limited access holds the keys of
those workspaces only, and every command works only within them; it suits
automation and AI tools ([Model Context Protocol Server](ai-agents.md)).
`refmd login --restricted` tells the user to choose limited access.

### Global options

| Option | Environment variable | Meaning |
| --- | --- | --- |
| `--server URL` | `REFMD_SERVER` | The server. Defaults to the most recently used one. |
| `--account ID` | `REFMD_ACCOUNT` | The signed-in account on this device, by base64url `@id`. Defaults to the most recently used one. |
| `--data-dir DIR` | `REFMD_DATA_DIR` | The data directory. |
| `--json` | | Prints results and errors as JSON (section 5). |
| `--timeout SECONDS` | | How long to wait for the server; 60 by default. |

## 2. Commands

| Command | Does |
| --- | --- |
| `refmd login [--no-browser] [--recovery-key \| --restricted]` | Signs in to an existing account, adding this device to it if needed (section 1). With `--restricted`, asks to be added with limited access. |
| `refmd logout [--force]` | Signs out and deletes this device's data and key. Refuses while changes wait to be sent, unless `--force`. |
| `refmd status` | Shows the accounts on this device, the device's access, their workspaces, and what waits to be sent. Does not connect. |
| `refmd account create [--no-browser]` | Signs in and creates the account. |
| `refmd account usage` | Shows storage usage and quota limits for the account and its workspaces. |
| `refmd account handle [--set LOCALPART]` | Shows or claims this account's federated handle (`@localpart:server`). |
| `refmd account invites` | Lists pending federated workspace invitations addressed to this account. |
| `refmd account accept-invite ID` | Accepts a pending federated workspace invitation and joins the workspace. |
| `refmd account decline-invite ID` | Declines a pending federated workspace invitation locally. |
| `refmd account sign-out-everywhere --yes` | Signs out every device, revokes all active tokens, and deletes this device's local data and key (`--yes` required). |
| `refmd account delete [--send-code \| (--password PW \| --code CODE) --yes]` | Permanently deletes the account and its personal workspaces after re-authentication (`--yes` required when deleting). Refuses while shared workspaces still need ownership transfer or deletion. With `--send-code`, emails a one-time deletion code and exits. |
| `refmd device list` | Lists the account's devices. |
| `refmd device add [--emoji NAMES] [--restricted --workspace WORKSPACE... [--edit]]` | Waits for a new device to ask to join the account, shows its description and its seven emoji by name, and approves it if they match, or denies it. With `--emoji`, approves without asking if the new device shows those emoji, named in order, such as `"dog cat lion turtle flower moon cake"`. With `--restricted`, adds it with limited access to the given workspaces: reading and commenting, and changing documents with `--edit`. |
| `refmd device revoke DEVICE [--recovery-key KEY]` | Revokes another device of the account. Revoking a full device requires `--recovery-key`. |
| `refmd sync` | Sends waiting changes and receives the server's. |
| `refmd workspace list` | Lists the workspaces. |
| `refmd workspace create NAME` | Creates a workspace. |
| `refmd workspace delete WORKSPACE --yes` | Permanently deletes a workspace for every member (owner on a full device only; `--yes` required). |
| `refmd workspace leave WORKSPACE --yes` | Leaves a workspace and deletes its local copy (cannot be used by the sole remaining owner; `--yes` required). |
| `refmd workspace members WORKSPACE` | Lists the members and roles of a workspace. |
| `refmd workspace invite WORKSPACE TARGET [--role ROLE]` | Invites a user by email address or federated handle (`@localpart:server`). |
| `refmd workspace remove-member WORKSPACE ACCOUNT` | Removes a member from a workspace. |
| `refmd workspace set-role WORKSPACE ACCOUNT ROLE` | Changes a member's role in a workspace. |
| `refmd workspace promote-owner WORKSPACE ACCOUNT` | Promotes another workspace member to co-owner. |
| `refmd workspace transfer-owner WORKSPACE ACCOUNT [--demote-role ROLE]` | Atomically promotes another member to owner and demotes yourself (defaults to Admin). |
| `refmd ls [PATH] [-l] [-R]` | Lists the workspaces, or the contents of a workspace or folder. `-l` adds kinds and identifiers, and `-R` lists folders' contents too. |
| `refmd cat PATH` | Prints a document's text. |
| `refmd edit PATH` | Opens a document in `$VISUAL` or `$EDITOR`, and stores the text if it changed. |
| `refmd write PATH [-f\|--file FILE] [-p] [-t\|--type DOC_TYPE]` | Replaces a document's text with standard input or a file, creating the document if it does not exist. `-p` creates missing folders; `-t`/`--type` sets the document type when creating a new document (default `markdown`). |
| `refmd mkdir PATH [-p]` | Creates a folder. `-p` creates missing folders and accepts an existing one. |
| `refmd mv PATH (FOLDER \| --root)` | Moves a document or folder into a folder of the same workspace. With the workspace's path instead of a folder, or `--root` instead of a destination, moves it to the top of the workspace. |
| `refmd rename PATH TITLE` | Renames a document or folder. The title is taken as it is, without path escapes. |
| `refmd rm PATH` | Moves a document or folder, with everything in it, to the trash. |
| `refmd attach DOCUMENT FILE [--name NAME] [--offline]` | Encrypts and attaches a local file to a document and prints its relative Markdown path (`./attachments/...`). |
| `refmd attachments <list\|get\|add\|delete>` | Lists, downloads, adds, or deletes document attachments. |
| `refmd tags <list\|get\|set>` | Lists workspace tags or reads and updates a document's tags. |
| `refmd comments <list\|post\|resolve>` | Lists, posts, or resolves document comment threads. |
| `refmd history <list\|show\|restore>` | Lists, inspects, or restores past document versions. |
| `refmd links <list\|create\|revoke>` | Lists, creates, or revokes end-to-end encrypted share links. |
| `refmd trash list [WORKSPACE]` | Lists what is in the trash, with the time it was moved there. |
| `refmd trash restore PATH` | Restores a document or folder from the trash. |
| `refmd trash purge PATH [--yes]` | Deletes a document or folder in the trash permanently, for every member. Asks for confirmation on a terminal, which `--yes` skips; without a terminal, `--yes` is required. Needs the `purge` permission. |
| `refmd search QUERY [-w WORKSPACE]` | Searches titles, text, and tags on this device and prints matching paths. Supports `#tag`, `folder:`, `prop:key=val`, `before:YYYY-MM-DD`, `after:YYYY-MM-DD`, `"phrase"`, and `/regex/`. |
| `refmd watch [-w WORKSPACE] [--interval SECONDS] [--once]` | Continuously synchronizes and prints workspace and document changes (`--once` runs a single snapshot). |
| `refmd export PATH DIRECTORY [--force] [--backup]` | Writes a document, folder, or workspace as Markdown files, or a full backup with `--backup` (section 6). |
| `refmd import SOURCE PATH [--overwrite]` | Imports a Markdown file, directory, or `.zip` archive into a workspace or folder (section 6). |
| `refmd publish PATH [--allow-search-engines] [--withdraw]` | Publishes a document as a public web page, or withdraws it. The page asks search engines not to list it unless `--allow-search-engines` is given. |
| `refmd share [--link URL] [--password PW] [--name NAME] <info\|read\|edit\|comments\|comment\|mcp>` | Participates as a guest on an end-to-end encrypted share link without an account (reads `REFMD_SHARE_LINK`, `REFMD_SHARE_PASSWORD`, `REFMD_SHARE_NAME`). `share mcp` accepts the same `--http` flags as `refmd mcp`. |
| `refmd config <list\|get\|set\|unset>` | Inspects and changes end-to-end encrypted account UI settings. |
| `refmd theme <list\|install\|use\|remove>` | Manages end-to-end encrypted `.refmd-theme` packages and the active theme. |
| `refmd skill <install [--project \| --dir DIR] [--force] \| print>` | Installs or prints the bundled AI coding agent skill (`SKILL.md`). |
| `refmd plugin <init\|pack\|inspect\|schema>` | Scaffolds, packs, inspects, and prints the schema for RefMD WebAssembly plugins ([Plugins](../developers/plugin-api.md)). |
| `refmd mcp [OPTIONS]` | Serves the account's documents to AI tools over stdio or Streamable HTTP ([Model Context Protocol Server](ai-agents.md)). |

`refmd help COMMAND` describes each command's options.

## 3. Paths

A path names a workspace, and optionally the folders and the document within
it, separated by `/`:

```text
Notes                     a workspace
Notes/Projects            a folder at the top of the workspace
Notes/Projects/Plan       a document in that folder
```

- A segment is a workspace's name or an item's title, matched exactly.
- A segment may instead be `@` followed by the identifier of the workspace or
  item, in base64url without padding, as `ls -l` and `--json` show them. This
  names an item whose title is shared by another item in the same folder, which
  a title cannot.
- In a title, `\/` stands for `/`, `\\` for `\`, and a leading `\@` for `@`.
- Leading, trailing, and repeated `/` are ignored.

Quote paths that contain spaces or characters the shell interprets.

## 4. Synchronization

- **Reads** (`ls`, `cat`, `search`, `export`, `workspace list`, `workspace members`,
  `trash list`, `tags list/get`, `comments list`, `history list/show`,
  `attachments list/get`, `links list`, `config list/get`, `theme list`)
  use the copy on this device and do not connect. With `--sync`, they
  synchronize first.
- **Changes** (`workspace create`, `write`, `edit`, `mkdir`, `mv`, `rename`,
  `rm`, `attach`, `attachments add/delete`, `tags set`, `comments post/resolve`,
  `history restore`, `links create/revoke`, `import`, `trash restore`,
  `trash purge`, `config set/unset`, `theme install/use/remove`) synchronize
  before the change, so that it applies to the latest state, and after it, to
  send it. With `--offline`, they change only the copy on this device; the
  change is sent by the next command that synchronizes.
- `refmd publish` synchronizes first and then uploads the document.

A synchronization completes when the client has received everything the
server stored for the account and its workspaces, and the server has answered
every change and request sent from this device. If the server cannot be
reached within the timeout, the command fails with exit status 5; changes it
made are kept and sent later. Changes the server refuses are reported as
warnings, and changes it cannot accept yet, such as those that wait for a
storage quota, stay queued and are reported as waiting.

Items in the trash are left out of `ls`, `search`, `export`, and paths, except
in `trash restore` and `trash purge`. A folder's contents go to the trash and
return with it.

Concurrent edits by other devices merge with the client's changes. Running
several `refmd` commands for the same account at the same time is not
supported.

## 5. Output and Exit Statuses

Results go to standard output, and warnings and errors to standard error.
With `--json`, results are one JSON value on standard output, and each warning
and error is a JSON object on standard error:

```json
{"error": {"kind": "not_found", "message": "no workspace named \"Notes\""}}
```

| Exit status | `kind` | Meaning |
| --- | --- | --- |
| 0 | | Success |
| 1 | `failure` | Any other failure |
| 2 | `usage` | Invalid arguments or paths |
| 3 | `signed_out` | Not signed in, or the sign-in has expired |
| 4 | `not_found` | A workspace or path does not exist or is ambiguous |
| 5 | `offline` | The server could not be reached in time |

Items in JSON results carry `id`, `title`, `kind` (`markdown`, `folder`, or the
type of a plugin's document), `parent`, and `path`. `cat --json` adds `text`;
`search --json` adds `snippet` and `line`.

## 6. Export and Import

`refmd export` writes each Markdown document as `TITLE.md` and each folder as a
directory. Characters that file systems reserve become `_`, and titles that
differ only in case or reserved characters get ` (2)`, ` (3)`, and so on.
Links between exported documents become relative paths, and links to
documents outside the export keep only their text. Attachments are written to
an `attachments` directory at the top of the export and linked by relative
paths; attachments not yet on the device are reported and their links left as
they are. Existing files are kept unless `--force` is given, which replaces
them. Symbolic links inside the target directory, even ones that point
nowhere, are never written through: exporting onto one fails. Without
`--backup`, documents of plugin-defined types are skipped and reported; with
`--backup`, plugin documents are exported alongside a `refmd-backup.json`
manifest capturing tags, comments, and plugin data for full round-trip restore
via `refmd import`.

`refmd import` reads a Markdown file, directory, or `.zip` archive, making each
`.md` or `.markdown` file a document titled with the
file name without its extension, and each directory on the way to one a
folder. It reads folders of notes written with wiki links: wiki links (`[[Note]]`, `[[Note|text]]`,
`[[Note#Heading]]`) and relative Markdown links between the files become
links between the documents; embeds (`![[image.png]]`) and links to other
files in the source make those files attachments of the documents that use
them; tags in YAML front matter (`tags:`) and written as `#tag` become the
documents' tags, and the rest of the front matter is kept. Links in code are
left as they are, as are wiki links to notes that are not imported. Entries
whose names begin with `.`, such as a directory of an application's
settings, are ignored. Symbolic links are skipped, so that a directory
prepared by someone else cannot make the import upload files from outside it,
and the import descends at most 64 directories deep. Symbolic links, files
that no document uses, files larger than 100 MiB, and directories beyond that
depth are skipped and reported. The source given on the command line may
itself be a link. A document with the same title in the same folder is kept
unless `--overwrite` is given; folders with the same title are merged.

## 7. Security

- `refmd export` and `refmd cat` write plaintext outside the encrypted
  database, as any export does ([Threat Model](../architecture/security/threat-model.md), N10).
- `refmd edit` writes the document to a file readable only by the user, in a
  directory with a random name that only the user can open, inside the
  per-user runtime directory (`$XDG_RUNTIME_DIR` on Linux) or else the user's
  cache directory. Both are deleted when the command ends, also after an error.
  A directory left by a process that was killed is deleted by a later
  `refmd edit` after a day.
- `refmd import` reads only the files within the source directory, as
  described in section 6.
- `refmd publish` uploads the document's text to the server as plaintext, which
  anyone can then read. It runs no renderer plugins, so diagrams and formulas
  are published as code; the desktop and web clients publish them as images.
- `refmd logout` deletes the device's database and key. Changes not yet sent
  are lost.
