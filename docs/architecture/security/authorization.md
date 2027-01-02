# Authorization

This document specifies who may perform which operations in a workspace, how
roles are defined, and how each permission is enforced. Authorization changes
are recorded in the workspace authorization log described in the
[key hierarchy](../crypto/key-hierarchy.md). The claims this design supports
are listed in the [threat model](threat-model.md).

## 1. Principals and Base Access

- **Members** are accounts admitted to a workspace. Every member can read every
  folder and document in the workspace, together with its history, comments,
  and attachments, and receives the keys required to do so. A workspace has no
  folders or documents restricted to a subset of its members.
- **Owners** are members holding the owner role (section 3.1).
- **Guests** take part through a share link and can access only the resources
  the link covers, with the link's permission level (section 5).
- **Restricted devices** act for a member with a subset of the member's
  permissions (section 6).

Reading is therefore not a permission: it is the consequence of membership or
of holding a share link. All other operations require the permissions below.

## 2. Permissions

| Permission | Allows | Enforced by |
| --- | --- | --- |
| `edit` | Creating documents and folders; changing their content and titles; renaming, moving, tagging; adding attachments; importing; restoring a past version | Clients |
| `delete` | Moving documents and folders to the trash and restoring them from the trash | Clients |
| `purge` | Permanently deleting documents and folders from the trash | Server |
| `comment` | Adding comments; editing and deleting one's own comments; resolving threads | Clients |
| `manage_comments` | Deleting other principals' comments | Clients |
| `share` | Creating share links and guest invitations within one's own permissions, and changing or revoking those one created | Clients |
| `manage_sharing` | Changing and revoking share links created by others | Clients |
| `publish` | Publishing documents as plaintext web pages and withdrawing publications | Server |
| `view_audit` | Reading the workspace audit log; recording a new audit key | Keys |
| `manage_members` | Inviting and removing members; assigning roles within one's own permissions; replacing workspace keys at any time | Clients |
| `manage_roles` | Creating, changing, and deleting roles within one's own permissions | Clients |
| `manage_workspace` | Changing workspace settings, such as its name, retention periods, and workspace plugins | Clients |
| `automation` | Enrolling restricted devices (CLI / MCP agents) for the workspace, delivering scoped keys to them, and accessing the workspace via CLI / MCP | Clients |
| `personal_plugins` | Allowing personal plugins with document or network capabilities to access this workspace | Clients |
| `export` | Exporting documents and workspaces as Markdown, PDF, or other files | Clients |

**Enforced by clients** means that the change is signed, and every client
rejects it unless its signer holds the permission (section 7). A malicious
server cannot cause clients to accept such a change.

**Enforced by keys** means that the protected data is encrypted under a key
delivered only to principals holding the permission.

**Enforced by the server** means that the server performs the operation only
for principals holding the permission, on a request signed by one of the
principal's devices that is valid in the latest states (wire format, section
8.8), so that a login alone, a revoked device, or a restricted device outside
its scope cannot perform it. A malicious server can perform it
without authorization. Publication only discloses content to which the server
has been given plaintext, and permanent deletion is equivalent to the
withholding and deletion that a malicious server can always perform (threat
model N1).

`personal_plugins` and `export` are client-enforced guardrails for workspace
policy; they cannot cryptographically prevent an authorized member who holds
decryption keys from manually copying plaintext (threat model N4).

## 3. Roles

A role is a named set of permissions. Every member holds exactly one role.

### 3.1 Owner

The owner role is built in and cannot be changed or deleted. It holds every
permission, and additionally allows:

- assigning the owner role to a member and removing it from a member;
- removing a member who holds the owner role;
- deleting the workspace.

A workspace always has at least one owner. An operation that would leave it
without an owner is rejected. The operations reserved to owners are performed
from full devices.

### 3.2 Defined roles

Members holding `manage_roles` define, change, and delete other roles through
authorization log entries. The creation entry of a workspace defines three
roles, which can later be changed or deleted like any other:

| Role | Permissions |
| --- | --- |
| Admin | All fifteen permissions |
| Editor | `edit`, `delete`, `comment`, `share`, `export` |
| Viewer | None |

The creating member holds the owner role.

## 4. Rules

Let *P(m)* be the set of permissions of member *m* in the current
authorization state, where owners hold every permission.

1. **No escalation.** A member can grant only permissions it holds:
   - assigning role *r* to a member requires `manage_members` and
     *permissions(r)* ⊆ *P(author)*;
   - changing role *r* from permission set *A* to *B* requires `manage_roles`
     and *A* ∪ *B* ⊆ *P(author)*;
   - creating a share link requires `share` and that the link's permission
     level is within *P(author)* (section 5).
2. **No action against a more privileged member.** Removing member *t*, or
   changing *t*'s role, requires `manage_members` and *P(t)* ⊆ *P(author)*.
   Only owners can remove an owner or change an owner's role.
3. **Leaving.** Any member can remove itself, except the last owner.
4. **Role deletion.** A role can be deleted only while no member holds it.
5. **Share link changes.** A share link can be changed or revoked by its
   creator while the creator holds `share`, and by any member holding
   `manage_sharing`. Once a link has expired, any member can revoke it: an
   entry revoking a link is accepted from any member if the entry's `created`
   time is not earlier than the link's expiry in the state it follows.
6. **Owner continuity.** No entry may leave the workspace without an owner.
7. **Key replacement.** Replacing the workspace keys requires `manage_members`,
   except in two cases. While a replacement is pending after a member's removal
   (section 8), any member may perform it. A member whose account log, at the
   sequence its entry refers to, records the revocation of one of its own
   devices after the sequence its previous entry in the workspace referred to,
   may perform it with the reason `device_revoked`. Replacements are performed
   from full devices. When a member leaves, a remaining member replaces the
   keys, so the leaving member never receives them.

## 5. Share Links and Guests

A share link covers one document or one folder with everything beneath it, and
has one permission level:

| Level | Guests can | Required of the creator |
| --- | --- | --- |
| View | Read | `share` |
| Comment | Read and comment | `share`, `comment` |
| Edit | Read, comment, and edit | `share`, `comment`, `edit` |

Guests never hold `delete`, `purge`, `share`, or any management permission. A
guest acts at the link's level, and only on resources whose keys are wrapped
for the link: a guest's change to a resource under a key version is within the
link's scope only if a valid link key item of the link exists for that
resource and version.

A link accepts guests until it is revoked; anyone who holds it can join. The
number of guests is limited by the server only. A guest is removed by revoking
its link, after which the remaining guests of that link need a new link. A link
expires when an entry revoking it is accepted (section 4, rule 5); clients
never compare their own clock with a link's expiry to accept or reject a
change.

## 6. Restricted Devices

A restricted device's certificate lists the workspaces or resources and the
permissions it is granted. Enrolling a restricted device for a workspace,
delivering scoped keys to it for that workspace, and accessing the workspace
through the CLI / MCP server all require the account's role in that workspace
to hold `automation`. Its effective permissions in a workspace are the
intersection of that list with the permissions of its account's role. An entry
for a resource covers that resource only. A full device of the account delivers
to it only the keys within its scope. A full device changes the scope by
certifying the device again, with the same keys and the new scope; deliveries
name the device's valid certificate, so every full device delivers every key
within the new scope again, as it does after any new certificate of the
device. Narrowing the scope by a new certificate
does not replace keys already delivered; the device deletes what it held of
workspaces outside its new scope ([Local Storage](../local-storage.md), section 7). A restricted device cannot perform
operations reserved to owners or replace keys.

## 7. Evaluation

Whether a signed structure is accepted depends only on the structure, the other
structures it relies on, and the logs that the verifying client has verified.
It never depends on the order or time in which structures arrive. When a client
verifies new log records, it re-evaluates the structures that depend on them,
so every client that has verified the same logs reaches the same decision.

**Authorization log entries.** An entry takes effect only if its author is
permitted to perform its operation in the state produced by all previous
entries, and the author's device certificate is valid in the state of the
author's account log that the entry refers to. That reference never decreases
along the log for each author, so entries signed before a device was revoked
remain valid for every client, including one that verifies the log later, while
entries signed with the revoked device after its account has referred to the
revocation are rejected. The operations are:

- adding a member with a role; changing a member's role; removing a member;
- defining, changing, and deleting a role;
- creating, changing, and revoking a share link;
- replacing workspace keys;
- recording a new audit key;
- changing workspace settings;
- deleting the workspace, after which no entry follows and nothing that refers
  to a later state is accepted.

**Signers.** Every other signed structure records its signer's certificate
hash, the account log sequence and the authorization state that the signer had
verified (wire format, `Signer`). The signer is valid if:

1. for a device, its certificate is the device's valid certificate in the
   signer's account log at the recorded sequence, and that sequence is not
   lower than the one referred to by the latest entry of the same account at
   or before the referenced authorization state;
2. for a guest, its certificate is signed by the grant key of a link that is
   not revoked in the referenced state.

A client that cannot obtain the referenced account log state or authorization
state does not accept the structure until it can. A record inconsistent with
one the client has verified at the same sequence is a conflict (threat model,
C4).

The signer's **principal** is its account for a device, and its guest
certificate for a guest.

**Content changes.** Update batches, snapshots, attachments, and comment events
are accepted only if:

1. the signer is valid;
2. the principal holds the required permission in the referenced state: `edit`
   for update batches, snapshots, and attachments, and `comment` for comment
   events, where editing a comment also requires being its author and deleting
   a comment requires being its author or holding `manage_comments`;
3. the key version is the current version of the resource in the referenced
   state (key hierarchy, section 5.2); and
4. unless the change is covered by the resource's base snapshot, the principal
   still holds the permission in the latest state the client has verified,
   and a device signer's device is not revoked in the latest verified state
   of its account log. A device that the account certifies again, as it does
   with its remaining devices when it removes a full device, keeps what it
   signed under its earlier certificate.

The **base snapshot** of a resource is the snapshot with the greatest referenced
sequence among the snapshots that satisfy rules 1 to 4 without being covered;
ties are broken by the smaller signer certificate hash, then by the greater
header sequence. A change that fails rule 4 is discarded. Edits that no
snapshot covers when their author is removed, loses the permission, loses its
link, or has the signing device revoked are therefore discarded, while edits
already included in a snapshot remain part of the document.

A sender refers to the latest states it has verified. Edits made offline are
signed when they are sent, not when they are made. If a principal no longer
holds the required permission when it sends pending edits, for example after
losing `edit` while offline, the edits are not sent. They remain on the device,
where the user can still read and copy them.

**Keys and other signed structures.** These are accepted if the signer is valid
and the conditions below hold in the referenced state. Unlike content changes,
they are not discarded when the signer later loses membership, because other
structures depend on them.

| Structure | Conditions |
| --- | --- |
| Resource key item, in a batch | The batch's epoch is the current epoch; the version follows the resource's previous accepted version; and the signer is allowed by the table below |
| Link key items | The link is not revoked; each wrapped key matches its resource key item; and the signer is allowed by the table below |
| Workspace key delivery | The recipient is a member; the epoch exists; the key matches the epoch's key check |
| Guest key delivery | The link is not revoked; each key matches its resource key item |
| Restricted device delivery | Signed by a full device of the same account; every key matches its workspace key check or resource key item |
| Audit key delivery | The sender and the recipient hold `view_audit`; the seed generates the recorded key of its generation |
| Audit entry | The generation is current; once a reader opens it, the signer held the operation's permission for the resource (`edit` to create, move, rename, or restore a version; `delete` to move to the trash or restore; `purge`; `publish` to publish or withdraw), within scope |
| Notification | The recipient is a member; once the recipient opens it, its body names the same workspace, a mention or reply names a comment that the sender posted, with its excerpt, on a resource for which the sender holds `comment` (within a guest's link), and a share comes from a member holding `manage_members` (key hierarchy, section 6.7) |
| Guest profile | Signed with the key of a guest certificate of the same link; the link is not revoked in the latest verified state |

Presence messages are accepted only under the resource's current key version.

**Signers of each structure.** Each signed structure is accepted only from the
signers below, in addition to the conditions above and, for content changes,
rules 1 to 4. "Within scope" means that the restricted device's certificate
names the workspace, and, where a permission is named, grants it for the
resource (section 6). A guest acts only while its link is not revoked, and on
content only under key versions that the link's key items wrap (section 5).

| Structure | Full device of a member | Restricted device of a member | Guest |
| --- | --- | --- | --- |
| Authorization log entry | As the operation permits (section 4) | As the operation permits, never key replacement, audit keys, or operations reserved to owners | Never |
| Resource key item, first version of a resource | With `edit` for the resource | With `edit` for the resource, within scope | Never |
| Resource key item, later version | With `edit` for the resource, or while the resource needs a new key version | Never | Never |
| Link key items | Yes | For resources with `edit` within scope | Never |
| Workspace key delivery | Yes | Never | Never |
| Guest key delivery | Yes | Never | Never |
| Audit key delivery | With `view_audit` | Never | Never |
| Restricted device delivery | From its own account only | Never | Never |
| Member profile | Its own only | Never | Never |
| Account preferences | From its own account only | Never | Never |
| Enrollment response or decline | From its own account only, valid in the latest account log | Never | Never |
| Enrollment reveal | Signed with the key of the request it answers, by the new device | Never | Never |
| Update batch, snapshot, attachment | With `edit` for the resource | With `edit` for the resource, within scope | At the edit level |
| Comment event | With `comment` for the resource | With `comment` for the resource, within scope | At the comment or edit level |
| Audit entry | Yes | Within scope | Yes |
| Notification | Yes | Within scope | Yes |
| Guest profile | Never | Never | The guest of the certificate |
| Invitation | With `manage_members`, for a role it may give | With `manage_members` within scope, for a role it may give | Never |

An invitation is evaluated against the latest authorization state rather than
the referenced one, and only for thirty days after it was signed: an inviter
who has lost `manage_members`, or the right to give the role, invites no one
any more (wire format, section 8.9).

Resource keys are wrapped under the workspace key, which guests never hold,
and creating a later version replaces a key, which restricted devices cannot
do; deliveries distribute keys as part of their replacement and of adding
principals, which only full devices perform.

**Server checks.** The server evaluates the same rules with the shared core
before storing entries and changes, and refuses those that fail. Clients do not
rely on these checks.

## 8. Effect on Keys

Changing a member's role or a role's permissions does not replace workspace or
resource keys, because every member can read the whole workspace.

Keys are replaced when a principal loses access. Until the replacement is
recorded, clients do not encrypt new content under the affected keys and do not
deliver them:

- **Workspace keys** are pending replacement from a member's removal until a
  replacement entry follows it. A member who revokes one of its devices replaces
  them in every workspace of its account.
- **A resource needs a new key version** if the record of its current version
  refers to a state earlier than the latest removal of a member, the latest
  workspace key replacement with the reason `device_revoked`, or the latest
  revocation of a share link whose link key items cover the resource.
- **The audit key** is pending replacement after a principal holding
  `view_audit` loses it or is removed, and after a workspace key replacement
  with the reason `device_revoked` by a member holding `view_audit`. A member
  holding `view_audit` records the new key; the member whose device was revoked
  does so itself. While it is pending, clients write no audit entries.

### 8.1 V2 Key DAG State Resolution

On native **v2 federated DAG workspaces** (`dag_v2`, the default for all new
workspaces; [Wire Format](../crypto/wire-format.md), section 10.1), authorization
entries form a partial order rather than a single server-ordered sequence, and
every server and client deterministically converges on the same state:

- **Two-pass dynamic power-tier Kahn resolution:** Concurrent entries are
  ordered by signer `PowerTier` (owner > `manage_roles` > `manage_members` >
  `manage_sharing` > other), with LWW slot protection blocking concurrent
  lower-tier overwrites while allowing causal descendants.
- **Deterministic `AcceptInvite` & reversible `DeleteWorkspace`:** An
  `AcceptInvite` entry is valid only when `acceptance.created <= invite.expires`
  and the inviter held authority; a concurrent higher-tier `RemoveMember`
  reverses a lower-tier `DeleteWorkspace` during the 24-hour grace window.
- **Base snapshot dominance & key replacement:** Base snapshots are chosen by
  the Condorcet-free strict partial order `lex(covers_superset, auth_dominance)`.
  A workspace needs key replacement unless a single active key dominates every
  removal/revocation frontier; any poisoned key-chain ancestor triggers
  directed-taint quarantine of its descendants without tainting clean sibling
  branches.
- **Persistent trash and purge:** V2 workspaces record signed
  `ResourceTrashEvent` (47) and `ResourcePurgeTombstone` (48) entries in the
  workspace log; `ServerRequest` operations on purged resources are rejected.

## 9. Rationale

**Defined roles with a ceiling.** Workspaces differ in how they divide
responsibilities, so roles are defined by members rather than fixed. A single
rule, that no member can grant permissions it does not hold, bounds what any
role can do and keeps evaluation simple.

**No restricted folders.** Restricting folders to some members would require a
separate key distribution and authorization scope for every such folder.
Content that only some people may see belongs in a separate workspace, or is
shared with them through a share link.

**Deletion separate from editing.** Deletion removes content from every member's
view at once and is harder to undo than an edit, so it is granted separately.
