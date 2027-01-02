# Model Context Protocol Server

`refmd mcp` lets AI tools work with the user's RefMD documents through the
[Model Context Protocol](https://modelcontextprotocol.io/specification/2026-07-28)
(MCP). It is part of the [command-line client](cli.md): AI tools can either
start it as a subprocess over standard input and output, or connect to it over
**Streamable HTTP** (`refmd mcp --http`) with Bearer or OAuth 2.1 authentication.
Documents are always decrypted locally on the user's device, and changes are
encrypted there and synchronized like any other change.

## 1. Setup

Give the AI tool a dedicated restricted device so it can decrypt only approved
workspaces ([Command-Line Client](cli.md), section 1; section 5 below):

1. Sign in in its own data directory:

   ```sh
   refmd --data-dir ~/.local/share/refmd-mcp login --restricted --server https://refmd.example
   ```

2. Approve the request on an existing full device (via the UI prompt or
   `refmd device add --restricted --workspace Notes [--edit]`) after confirming
   both devices display the same seven emoji.

`refmd mcp` refuses to run on a full device unless `--full-device` is given.

Configure a stdio MCP client to launch `refmd mcp`:

```json
{
  "mcpServers": {
    "refmd": {
      "command": "refmd",
      "args": ["--data-dir", "/home/me/.local/share/refmd-mcp", "mcp"]
    }
  }
}
```

| Option | Meaning |
| --- | --- |
| `--read-only` | Offers only the tools that read (section 2). |
| `--workspace WORKSPACE` | Makes only this workspace visible, by name or `@id`. May be given several times. Without it, every workspace the device can use is visible. |
| `--offline` | Uses the copy on this device without connecting to the server. Changes are sent by the next `refmd` command that synchronizes. |
| `--allow-shared` | Allows changes that share links expose (section 5). |
| `--full-device` | Runs on a device with full access to the account, serving all its workspaces. |
| `--name NAME` | Display name advertised on live presence cursors while reading or editing documents (`REFMD_MCP_NAME`; defaults to the MCP client's `clientInfo.name` or `"AI Agent"`). |
| `--http [ADDR]` | Serves MCP Streamable HTTP at `/mcp` instead of stdio (defaults to `127.0.0.1:8787`). |
| `--token SECRET` | Static Bearer token and OAuth approval secret (`REFMD_MCP_TOKEN`; auto-generated at startup when omitted). |
| `--no-auth` | Disables authentication on loopback `--http` bindings (refused on non-loopback addresses or with `--public-url`). |
| `--public-url URL` | External HTTPS origin (`REFMD_MCP_PUBLIC_URL`, e.g. `https://mcp.example.com`) advertised in OAuth 2.1 metadata when exposed behind a reverse proxy or tunnel for remote Custom Connectors (Meta Muse, Claude, ChatGPT). |
| `--allow-origin ORIGIN` | Additional allowed browser `Origin` headers for `--http`; may be repeated. |
| `--server`, `--data-dir`, `--timeout` | As for every `refmd` command. |

### Streamable HTTP and Remote Connectors (Meta Muse, Claude, ChatGPT)

To connect a Streamable HTTP client locally (for example, Muse Code or Cursor):

```sh
refmd --data-dir ~/.local/share/refmd-mcp mcp --http 127.0.0.1:8787
```

It prints a generated Bearer token and serves `/mcp` over Streamable HTTP with
strict `Origin` validation and per-session `MCP-Session-Id` tracking.

To connect a remote AI Custom Connector that uses OAuth 2.1 (Meta Muse, Claude,
ChatGPT) while keeping RefMD's server zero-knowledge, run `refmd mcp --http`
on your own machine or trusted host behind an HTTPS tunnel or reverse proxy
(such as Tailscale Funnel, Cloudflare Tunnel, or Caddy):

```sh
refmd --data-dir ~/.local/share/refmd-mcp mcp \
  --http 127.0.0.1:8787 \
  --public-url https://mcp.example.com
```

Then register `https://mcp.example.com/mcp` as a Custom Connector and approve
the browser prompt with the operator's server token (`REFMD_MCP_TOKEN` or the
generated startup token); see section 7 for the OAuth 2.1 endpoints.

In stdio mode, the server writes only protocol messages to standard output and
diagnostics to standard error, exiting when standard input ends. For guest
access to a single end-to-end encrypted share link without an account,
`refmd share mcp` (also supporting `--http`) runs a guest MCP server
(`refmd-share`, URI scheme `refmd-share://document/{id}`) offering
`list_documents`, `read_document`, `list_comments`, plus `add_comment` (on
comment/edit links) and `edit_document` / `replace_document` (on edit links).

## 2. Tools

| Tool | Changes | Does |
| --- | --- | --- |
| `list_workspaces` | | Lists the visible workspaces. |
| `list_documents` | | Lists the documents and folders of a workspace or folder, or of every visible workspace, with their paths and URIs. `recursive` (default true) includes folders' contents, and `limit` (default 500) bounds the result. |
| `search_documents` | | Searches titles, text, tags, folders, frontmatter properties, dates, and `/regex/` patterns, returning matching documents with excerpts. |
| `read_document` | | Returns a document's metadata and text. |
| `create_document` | Yes | Creates a document at a new path (`type` defaults to `markdown`, or a plugin document type such as `org.refmd.bases/base`); `create_folders` creates missing folders. |
| `edit_document` | Yes | Applies edits, each replacing `old_text` (must occur once) with `new_text`. Either every edit applies or none does. |
| `replace_document` | Yes | Replaces a document's whole text, after the user confirms it. |
| `create_folder` | Yes | Creates a folder. |
| `move_item` | Yes | Moves a document or folder into a folder of the same workspace, or to its top level. |
| `rename_item` | Yes | Gives a document or folder a new title. |
| `trash_item` | Yes | Moves a document or folder, with everything in it, to the trash, after the user confirms it. |
| `list_trash` | | Lists trashed documents and folders in a workspace or across visible workspaces. |
| `restore_from_trash` | Yes | Restores a trashed document or folder. |
| `get_tags` | | Lists tags on a document. |
| `set_tags` | Yes | Replaces a document's tags. |
| `list_workspace_tags` | | Lists tags and usage counts across visible documents in a workspace. |
| `list_comments` | | Lists comment threads on a document. |
| `post_comment` | Yes | Starts a new comment thread or replies to an existing thread (requires `comment`). |
| `resolve_comment_thread` | Yes | Marks a comment thread resolved or unresolved (requires `comment`). |
| `list_attachments` | | Lists encrypted attachments on a document. |
| `get_attachment` | | Returns an attachment's metadata and base64 content. |
| `add_attachment` | Yes | Encrypts and attaches a base64-encoded file to a document. |
| `delete_attachment` | Yes | Detaches an attachment from a document and deletes unreferenced local cache chunks, after the user confirms it. |
| `list_versions` | | Lists saved version history entries of a document. |
| `get_version_text` | | Reads the text of a past document version. |
| `restore_version` | Yes | Restores a document's text to a past version, after the user confirms it. |
| `get_backlinks` | | Lists documents linking to a target document. |
| `get_workspace_graph` | | Returns nodes and edges of the wiki-link graph for a workspace. |

Each tool declares a JSON Schema for its arguments and annotations stating
whether it is read-only, destructive (`replace_document`, `trash_item`,
`delete_attachment`, `restore_version`), or idempotent. Results carry structured
content and JSON text; for `read_document`, the first text block holds metadata
JSON, the second holds raw text, and `structuredContent` holds both under
`{"document": ..., "text": ...}`. When connected, `read_document`,
`create_document`, `edit_document`, and `replace_document` advertise live
presence on the active document.

A tool that cannot do what it was asked (for example, missing path or ambiguous
`old_text`) returns `isError: true` with an actionable message. `edit_document`
merges with concurrent edits; `replace_document` overwrites concurrent edits in
the replaced range. No tool purges documents permanently: `trash_item` moves to
the trash, which the user empties.

`replace_document`, `trash_item`, `delete_attachment`, and `restore_version`
require user confirmation for each call:

- Over stdio, a client supporting MCP form-mode elicitation is asked directly
  (via `input_required` in revision 2026-07-28, valid once for ten minutes for
  identical arguments; or `elicitation/create` in earlier revisions).
- Over `--http` (where legacy server-to-client `elicitation/create` callbacks
  are unavailable), or with clients lacking elicitation, the call fails with a
  message asking the model to confirm with the user and retry with
  `confirm: true`.

### Prompts

The server exposes three prompt templates via `prompts/list` and `prompts/get`:
`summarize-document`, `review-comments`, and `search-notes`.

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

What the server can see and change is bounded by the device it runs as, by its
options, and by the account's role:

- **A device with limited access** (a restricted device;
  [Key Hierarchy](../architecture/crypto/key-hierarchy.md), section 2.4) holds a certificate
  naming its workspaces (or single documents) and permissions (`comment`,
  `edit`, `delete`). It receives only those workspaces' keys, so it cannot
  decrypt anything else. Tools are filtered to the permissions granted by the
  certificate (reading tools only when none of `comment`, `edit`, or `delete`
  are granted).
- **A device with full access** holds the keys of every workspace of the
  account. The options below limit what the server offers, not what the device
  can decrypt. When the server runs as such a device, it says so on standard
  error.
- `--workspace` limits the visible workspaces further, and `--read-only`
  removes all mutating tools; calling one fails as an unknown tool.
- In each workspace, the account's role must hold `automation` for **any**
  MCP operation (including listing workspaces, listing/searching/reading
  documents, and reading resources); workspaces lacking `automation` are hidden
  as nonexistent. Mutations additionally require `comment` for posting or
  resolving comments, `edit` for creating, editing, tagging, attaching,
  restoring, moving, or renaming, and `delete` for moving items to the trash
  ([Authorization](../architecture/security/authorization.md), section 2).

Workspaces and documents outside these bounds are reported as not existing,
in the same way as names that exist nowhere.

**Share links.** Anyone holding a share link reads the document or folder it
names and everything beneath it ([Authorization](../architecture/security/authorization.md)).
A model that was tricked by text in a document could copy private content into
such a place. Without `--allow-shared`, the server therefore refuses mutations
that affect items or folders covered by an active share link (creating, moving
into, editing, replacing, renaming, setting tags, posting/resolving comments,
adding/deleting attachments, restoring versions, or restoring from trash); the
result tells the model to leave the change to the user. Results describe a
covered item with `share_link`: `view`, `comment`, or `edit`, the level of the
most permissive link that covers it.

## 6. Synchronization

The server synchronizes with the RefMD server in the background while it runs,
so tools see changes made elsewhere. A tool that changes a workspace sends the
change before it returns. If the RefMD server cannot be reached, the change is
kept on the device, sent later, and the result carries a warning.

## 7. Protocol

- **Transport:** standard input and output (one JSON-RPC 2.0 message per line),
  or MCP Streamable HTTP (`POST /mcp`, `DELETE /mcp`, `OPTIONS *`, `GET /mcp`
  returning `405`) with `--http`. When authentication is enabled, the HTTP
  server also exposes RFC 9728 (`GET /.well-known/oauth-protected-resource` and
  `/.well-known/oauth-protected-resource/mcp`), RFC 8414
  (`GET /.well-known/oauth-authorization-server` and
  `/.well-known/openid-configuration`), RFC 7591 dynamic client registration
  (`POST /oauth/register`), and OAuth 2.1 PKCE `S256` (`GET`/`POST /oauth/authorize`,
  `POST /oauth/token`).
- **Revisions:** 2026-07-28, with the protocol version and client capabilities
  in each request's `_meta`, and `server/discover`. Earlier revisions
  (2025-11-25, 2025-06-18, 2025-03-26, and 2024-11-05) are served after an
  `initialize` request, which selects the requested revision if it is one of
  these and 2025-11-25 otherwise.
- **Capabilities:** `tools`, `resources` (with `subscribe: true`, up to 1,000
  subscriptions via `resources/subscribe` and `resources/unsubscribe`), and
  `prompts` (`prompts/list`, `prompts/get`). Completion is not supported. Over
  stdio, mutations to subscribed resources emit `notifications/resources/updated`,
  and confirmations use form-mode elicitation (`input_required` in 2026-07-28;
  `elicitation/create` in earlier revisions). Over `--http`, server-initiated
  SSE notifications and legacy `elicitation/create` callbacks are not sent.
- **Errors:** unknown methods return `-32601`, unknown tools and malformed
  parameters `-32602`, unsupported protocol versions `-32022` with the
  supported versions, and resources that do not exist `-32602` with the URI.
- **Caching:** in revision 2026-07-28, `server/discover`, `tools/list`,
  `resources/templates/list`, and `prompts/list` carry a 1-hour public TTL;
  resource lists and contents are immediately stale.
- **Pagination:** `resources/list` returns up to 1,000 resources per page.

## 8. Security

- An AI tool receives the plaintext of every document it reads or searches,
  and the service that runs its model may receive it too. Anyone who can read
  content can copy it ([Threat Model](../architecture/security/threat-model.md), N4). Limit the
  server with `--workspace` and `--read-only` to what the tool needs.
- Documents may contain text written by others, including instructions aimed
  at the AI tool. Keep the AI tool's confirmation of tool calls enabled for
  tools that change workspaces. The server asks the user before replacing text,
  moving items to the trash, deleting attachments, or restoring past versions,
  and refuses changes that share links would expose unless `--allow-shared` is
  given (sections 2 and 5).
- Give the AI tool a device with limited access (section 1), so that a
  compromised tool or server process can reach only the workspaces of that
  device's certificate. A device's access is revoked from another device of
  the account.
- Changes the server makes are signed by its device and attributed to the
  account.
