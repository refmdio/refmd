# Sharing & Collaboration

RefMD supports real-time collaboration inside shared workspaces, cross-server invitations, inline comments, and encrypted share links for external guests.

## Workspaces and member roles

Each workspace has its own member list and encryption keys. Adding someone to one workspace never gives them access to your other workspaces.

| Role | What they can do |
| --- | --- |
| **Viewer** | Read documents, attachments, and comments |
| **Editor** | Viewer + create, edit, comment on, move, and trash documents and folders |
| **Admin** | Editor + invite/remove members, change roles, manage share links, and update workspace settings |
| **Owner** | Admin + promote or transfer ownership and delete the workspace |

## Invite members to a workspace

1. Switch to the workspace you want to share.
2. Click the workspace switcher at the bottom-left → **Workspace settings → Members**.
3. Enter the person's **email address** (if they are on the same server) or their **federated handle** such as `@alice:notes.example.org` (if they are on another RefMD server).
4. Choose a role and click **Invite**.

> Note: Inviting or removing members and changing roles require an active internet connection so access changes stay consistent across all members.

### Claiming a federated handle

To let people on other RefMD servers invite you:

1. Open **Settings → Account** (or run `refmd account handle --set <your-name>` in the CLI).
2. Claim your handle (for example, `@alice:app.refmd.io`).
3. Incoming cross-server invitations appear in your notifications (and in `refmd account invites`), where you can accept or decline them.

## Inline comments and live presence

- **Presence**: While collaborating in a shared workspace, you can see who else is viewing or editing the same note.
- **Comments**: Open the **Comments** panel on any document to start a thread, reply, or mark a thread resolved. Comments are end-to-end encrypted like the document itself.

## Encrypted share links (guests & external AI tools)

To share a single document without inviting someone to the entire workspace:

1. Open the document and click **Share** in the top-right toolbar.
2. Under **Links**, click **New link**.
3. Choose:
   - **Access**: `Can view`, `Can comment`, or `Can edit`
   - **Who can join**: `Anyone with the link` or `One named guest`
   - **Expiry**: Optional expiration time
4. Click **Create link** to copy the URL (or **Create for AI** to copy a ready-to-paste prompt for an AI tool using `refmd share mcp`).

The decryption key is stored in the `#` fragment of the link, so the server never sees it. You can revoke any share link at any time from the same **Share** dialog—revoking immediately cuts off access.

## Leaving or deleting a workspace

- **Leave workspace**: Available in **Workspace settings** (or `refmd workspace leave WORKSPACE --yes`). If you are the sole owner of a shared workspace, promote another member to Owner or transfer ownership first.
- **Delete workspace**: Permanently removes the workspace for all members (Owner on a full device only).
