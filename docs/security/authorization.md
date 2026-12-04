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
| `manage_sharing` | Revoking share links and guests created by others | Clients |
| `publish` | Publishing documents as plaintext web pages and withdrawing publications | Server |
| `view_audit` | Reading the workspace audit log; recording a new audit key | Keys |
| `manage_members` | Inviting and removing members; assigning roles within one's own permissions; replacing workspace keys at any time | Clients |
| `manage_roles` | Creating, changing, and deleting roles within one's own permissions | Clients |
| `manage_workspace` | Changing workspace settings, such as its name, retention periods, and recommended plugins | Clients |

**Enforced by clients** means that the change is signed, and every client
rejects it unless its signer holds the permission (section 7). A malicious
server cannot cause clients to accept such a change.

**Enforced by keys** means that the protected data is encrypted under a key
delivered only to principals holding the permission.

**Enforced by the server** means that the server performs the operation only
for principals holding the permission. A malicious server can perform it
without authorization. Publication only discloses content to which the server
has been given plaintext, and permanent deletion is equivalent to the
withholding and deletion that a malicious server can always perform (threat
model N1).

Exporting content and granting plugins network access are not permissions.
Any principal who can read content can copy it (threat model N4), so neither
can be enforced.

## 3. Roles

A role is a named set of permissions. Every member holds exactly one role.

### 3.1 Owner

The owner role is built in and cannot be changed or deleted. It holds every
permission, and additionally allows:

- assigning the owner role to a member and removing it from a member;
- removing a member who holds the owner role;
- deleting the workspace.

A workspace always has at least one owner. An operation that would leave it
without an owner is rejected.

### 3.2 Defined roles

Members holding `manage_roles` define, change, and delete other roles through
authorization log entries. The creation entry of a workspace defines three
roles, which can later be changed or deleted like any other:

| Role | Permissions |
| --- | --- |
| Admin | All twelve permissions |
| Editor | `edit`, `delete`, `comment`, `share` |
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
   `manage_sharing`. The same applies to the guests of the link.
6. **Owner continuity.** No entry may leave the workspace without an owner.
7. **Key replacement.** Replacing the workspace keys requires `manage_members`,
   except that any member may replace them after a member has been removed
   since the current keys were created, and a member may replace them after
   revoking one of its own devices. After a removal, clients do not encrypt new
   content until the keys are replaced. When a member leaves, a remaining member
   replaces the keys, so the leaving member never receives them.

## 5. Share Links and Guests

A share link covers one document or one folder with everything beneath it, and
has one permission level:

| Level | Guests can | Required of the creator |
| --- | --- | --- |
| View | Read | `share` |
| Comment | Read and comment | `share`, `comment` |
| Edit | Read, comment, and edit | `share`, `comment`, `edit` |

Guests never hold `delete`, `purge`, `share`, or any management permission. A
guest's certificate limits the guest to the link's resources and level, and
expires no later than the link.

## 6. Restricted Devices

A restricted device's certificate lists the workspaces or resources and the
permissions it is granted. Its effective permissions in a workspace are the
intersection of that list with the permissions of its account's role. A full
device of the account delivers to it only the keys within its scope.

## 7. Evaluation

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
- creating, changing, and revoking a share link; revoking a guest;
- replacing workspace keys;
- recording a new audit key;
- changing workspace settings;
- deleting the workspace.

**Content changes.** Update batches, snapshots, and comments are signed by the
device or guest that sends them, and their headers refer to an authorization
state (an entry's sequence number and hash). A client accepts a content change
only if:

1. the signer's principal holds the required permission in the referenced
   state;
2. the referenced state is the latest authorization state the sender had
   verified when it sent the change; edits made offline are signed when they
   are sent, not when they are made;
3. along the sequence of changes to one resource, the referenced states never
   decrease.

Rules 2 and 3 prevent a removed principal from continuing to submit changes
by referring to a state from before its removal: once any change to a resource
refers to a state after the removal, no later change to that resource can
refer to an earlier state.

If a principal no longer holds the required permission when it sends pending
edits, for example after losing `edit` while offline, the edits are not sent.
They remain on the device, where the user can still read and copy them.

**Server checks.** The server evaluates the same rules with the shared core
before storing entries and changes, and refuses those that fail. Clients do not
rely on these checks.

## 8. Effect on Keys

Changing a member's role or a role's permissions does not replace workspace or
resource keys, because every member can read the whole workspace. Removing a
member, revoking a device, and revoking a share link or guest replace keys as
specified in the key hierarchy. Removing `view_audit` from a principal replaces
the audit key.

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
