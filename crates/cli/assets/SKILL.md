---
name: refmd
description: Operate RefMD end-to-end encrypted Markdown workspaces via the `refmd` CLI or `refmd mcp` server. Use when reading, searching, creating, editing, organizing, attaching files to, syncing, or sharing RefMD notes.
---

# RefMD CLI Skill

`refmd` is the local-first, end-to-end encrypted command-line client for RefMD. All encryption and decryption happen locally on the device; the server only ever stores ciphertext.

## Authentication (recommended for AI agents)

Always check whether the device is already signed in before asking the user to log in:

```bash
refmd status --json
```

If not signed in, ask the user to enroll this CLI as a **restricted device** (least-privilege access to selected workspaces only):

```bash
refmd login --server https://app.refmd.io --restricted
```

Then the user approves the device in the RefMD web or desktop app and chooses which workspaces it may access.

## Global flags

- `--json` — Machine-readable JSON output for results and errors (prefer this when parsing output).
- `--server <URL>` (or `REFMD_SERVER`) — Target server URL (defaults to most recently used).
- `--data-dir <DIR>` (or `REFMD_DATA_DIR`) — Override local database directory.
- `--timeout <SECONDS>` — Network timeout (default: `60`).

## Path syntax

- Workspaces can be addressed by name or bare `@<id>`. Documents and folders are addressed by path (`"Personal/Notes/Meeting"`) or with `@<id>` in their parent path (`"Personal/@<id>"` at the workspace root, or `"Personal/Notes/@<id>"` inside a folder).
- Quote paths that contain spaces or non-ASCII characters.

## Core commands

### Inspect & search
```bash
refmd ls --json                        # List accessible workspaces
refmd ls "Personal" -R --long --json   # List documents/folders recursively with IDs
refmd cat "Personal/Welcome" --sync    # Sync first, then print Markdown body
refmd search "roadmap" --json          # Full-text search across titles, body, and #tags
refmd search "#todo" -w "Personal"     # Search by tag within one workspace
```

### Create & edit
```bash
# Create or replace a document from stdin (creates missing parent folders with -p)
printf '# Notes\n\nBody\n' | refmd write "Personal/Projects/Plan" -p

# Write from a local file (use -t/--type for non-markdown plugin document types)
refmd write "Personal/Projects/Plan" -f ./plan.md

# Create a folder, move (use --root to move to workspace top level), rename, or soft-delete to trash
refmd mkdir "Personal/Projects" -p
refmd mv "Personal/Draft" "Personal/Projects"
refmd mv "Personal/Projects/Draft" --root
refmd rename "Personal/Projects/Draft" "Final Spec"
refmd rm "Personal/Projects/Old"
```

### Attachments, sync, import/export, and sharing
```bash
refmd sync                                             # Push local changes and pull remote updates
refmd attach "Personal/Plan" ./diagram.png --json      # Encrypt & attach file; prints relative path
refmd export "Personal" ./backup --force               # Export workspace to local Markdown files
refmd import ./docs "Personal/Imported"                # Import Markdown files/folders
refmd trash list --json                                # List trashed items (shows exact restore paths)
refmd trash restore "Personal/@<id>"                   # Restore from trash (include parent folders if nested)
```

### Guest access via E2EE share link
```bash
refmd share --help                                     # Read/edit via a share link without an account
```

### Model Context Protocol (MCP) server
`refmd` ships a built-in stdio MCP server for direct tool integration:

```bash
refmd mcp --read-only                  # Read-only MCP server
refmd mcp --workspace "Personal"       # Scope MCP server to specific workspace(s)
refmd mcp --name "Claude"              # Set display name on live presence cursors
refmd mcp --full-device                # Required when running on a full-access device
```

## Safety rules

1. **Prefer `--sync` before reading** (`refmd cat --sync`, `refmd ls --sync`) when freshness matters, and run `refmd sync` after batch writes.
2. **Never run destructive commands** (`refmd rm`, `refmd trash purge`, `refmd logout --force`, `refmd publish`) without explicit user confirmation.
3. **Never print or log recovery keys** or private credentials.
4. **Preserve front matter and existing structure** when updating notes: read with `refmd cat` first, modify carefully, then write back with `refmd write`.
