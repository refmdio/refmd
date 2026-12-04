# Model Context Protocol Server

`refmd mcp` lets AI tools work with the user's RefMD documents through the
[Model Context Protocol](https://modelcontextprotocol.io/specification/2026-07-28)
(MCP). It is part of the [command-line client](cli.md): the AI tool starts it
as a subprocess and exchanges messages with it over standard input and output.
Documents are decrypted on the user's device, and changes are encrypted there
and synchronized like any other change.

## 1. Setup

Sign in with the command-line client first (`refmd account create` or
`refmd login`; see [Command-Line Client](cli.md), section 1). Then configure the
AI tool to start `refmd mcp`. Most tools accept a configuration like this:

```json
{
  "mcpServers": {
    "refmd": {
      "command": "refmd",
      "args": ["mcp", "--workspace", "Notes"]
    }
  }
}
```

| Option | Meaning |
| --- | --- |
| `--read-only` | Offers only the tools that read (section 2). |
| `--workspace WORKSPACE` | Makes only this workspace visible, by name or `@id`. May be given several times. Without it, every workspace of the account is visible. |
| `--offline` | Uses the copy on this device without connecting to the server. Changes are sent by the next `refmd` command that synchronizes. |
| `--server`, `--data-dir`, `--timeout` | As for every `refmd` command. |

The server writes only protocol messages to standard output, and diagnostics
to standard error. It exits when standard input ends.

## 2. Tools

| Tool | Changes | Does |
| --- | --- | --- |
| `list_workspaces` | | Lists the visible workspaces. |
| `list_documents` | | Lists the documents and folders of a workspace or folder, or of every visible workspace, with their paths and URIs. `recursive` (default true) includes folders' contents, and `limit` (default 500) bounds the result. |
| `search_documents` | | Searches titles and text for a word or phrase, ignoring case, and returns matching documents with an excerpt. |
| `read_document` | | Returns a document's text. |
| `create_document` | Yes | Creates a Markdown document at a path that does not exist yet; `create_folders` creates missing folders. |
| `edit_document` | Yes | Applies edits, each replacing `old_text`, which must occur exactly once, with `new_text`. Either every edit applies or none does. |
| `replace_document` | Yes | Replaces a document's whole text. |
| `create_folder` | Yes | Creates a folder. |
| `move_item` | Yes | Moves a document or folder into a folder of the same workspace, or to its top level. |
| `rename_item` | Yes | Gives a document or folder a new title. |
| `trash_item` | Yes | Moves a document or folder, with everything in it, to the trash, from which the user can restore it. |

Each tool declares a JSON Schema for its arguments and annotations that state
whether it only reads, whether it may overwrite or remove what others see
(`replace_document`, `trash_item`), and whether repeating it has no further
effect. Results carry structured content,
and the same data as JSON text. `read_document` adds the document's text as a
second text block.

A tool that cannot do what it was asked, for example because a path does not
exist or `old_text` is ambiguous, returns a result with `isError` set and a
message that says how to correct the call. Edits to a document are merged with
concurrent edits by others; `edit_document` changes only the edited parts,
while `replace_document` overwrites concurrent edits to the parts it replaces.

No tool deletes permanently: `trash_item` moves to the trash, which the user
empties.

## 3. Referring to Documents

Tools accept a document or folder in either of two forms:

- **URI:** `refmd://items/{workspace}/{item}`, where both identifiers are
  base64url without padding. Every result that names an item includes its
  `uri`, which stays the same when the item is renamed or moved.
- **Path:** the workspace's name, then folder titles and the title, separated
  by `/`, as in [Command-Line Client](cli.md), section 3.

Workspaces are given by name or `@id`.

## 4. Resources

Every Markdown document of the visible workspaces is a resource with its URI,
its path as its name, and the media type `text/markdown`. Documents of
plugin-defined types are `text/plain`. Folders are not resources. The resource
template `refmd://items/{workspace}/{item}` describes the URIs. Reading a
resource returns the document's text. Reading a URI outside the visible
workspaces, or of an item in the trash, fails as a resource that does not
exist.

## 5. Scope and Permissions

What the server offers is bounded in three ways:

- `--workspace` limits the visible workspaces. Items of other workspaces are
  reported as not existing.
- `--read-only` removes the tools that change workspaces; calling one fails as
  an unknown tool.
- In each workspace, changes need the account's permissions: `edit` for
  creating, changing, moving, and renaming, and `delete` for moving to the
  trash ([Authorization](security/authorization.md), section 2).

The server runs as the command-line client's device, which is a full device of
the account and holds the keys of all its workspaces. The options above limit
what the server offers, not what the device can decrypt. Running the MCP server
as a restricted device is planned: a full device of the account will certify it
with only the workspaces and permissions it needs, and deliver to it only the
keys within that scope ([Key Hierarchy](crypto/key-hierarchy.md),
section 2.4), so that the scope is enforced cryptographically.

## 6. Synchronization

The server synchronizes with the RefMD server in the background while it runs,
so tools see changes made elsewhere. A tool that changes a workspace sends the
change before it returns. If the RefMD server cannot be reached, the change is
kept on the device, sent later, and the result carries a warning.

## 7. Protocol

- **Transport:** standard input and output, one JSON-RPC 2.0 message per line.
- **Revisions:** 2026-07-28, with the protocol version and client capabilities
  in each request's `_meta`, and `server/discover`. Earlier revisions
  (2025-11-25, 2025-06-18, 2025-03-26, and 2024-11-05) are served after an
  `initialize` request, which selects the requested revision if it is one of
  these and 2025-11-25 otherwise.
- **Capabilities:** tools and resources. The server sends no notifications and
  does not support subscriptions, prompts, or completion.
- **Errors:** unknown methods return `-32601`, unknown tools and malformed
  parameters `-32602`, unsupported protocol versions `-32022` with the
  supported versions, and resources that do not exist `-32602` with the URI.
- **Caching:** in revision 2026-07-28, the discovery result and the lists of
  tools and resource templates may be reused for an hour; lists and contents of
  resources are immediately stale.
- **Pagination:** `resources/list` returns up to 1,000 resources per page.

## 8. Security

- An AI tool receives the plaintext of every document it reads or searches,
  and the service that runs its model may receive it too. Anyone who can read
  content can copy it ([Threat Model](security/threat-model.md), N4). Limit the
  server with `--workspace` and `--read-only` to what the tool needs.
- Documents may contain text written by others, including instructions aimed
  at the AI tool. Keep the AI tool's confirmation of tool calls enabled for
  tools that change workspaces.
- The server acts with the account's permissions. Changes it makes are signed
  by the command-line client's device and attributed to the account.
