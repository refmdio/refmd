# Backup, Upgrade & Administration

## Backups

To restore a consistent RefMD deployment, back up **both**:

1. **PostgreSQL**: Use point-in-time recovery (PITR), such as continuous WAL archiving, or consistent `pg_dump` snapshots.
2. **Attachment storage**: Snapshot `REFMD_STORAGE_DIR` or enable bucket versioning on your S3-compatible bucket.

An attachment chunk restored without its corresponding database manifest is automatically cleaned up after a day.

> Backups contain encrypted workspace ciphertext, account records, server-visible metadata, and any published pages (which are plaintext). Protect backup storage with the same care as your primary database.

## Upgrading

RefMD schema migrations within a major version are additive, so existing application nodes keep serving traffic while migrations run:

1. Pull the new container image (verify its Cosign signature if desired—see [Releases](releases.md)):
   ```sh
   docker compose pull
   ```
2. Run migrations and restart the server:
   ```sh
   docker compose --env-file refmd.env up -d
   ```
   (The `migrate` service in `compose.yaml` runs `bin/refmd eval 'Refmd.Release.migrate()'` before `refmd` starts.)
3. Verify `GET /readyz` returns `200`.

Daily retention runs automatically at `03:17 UTC` as a background job ([Sync Protocol](../architecture/sync-protocol.md), section 8.3).

## Operator administration commands

Run administrative commands against a running Docker Compose deployment with:

```sh
docker compose exec refmd /app/bin/refmd eval 'Refmd.Release.admin()' <COMMAND>
```

(Outside Docker Compose, run `/app/bin/refmd eval 'Refmd.Release.admin()' <COMMAND>`; in a development checkout, use `mix refmd.admin <COMMAND>`.)

| Command | Effect |
| --- | --- |
| `users` | Lists users with their state, account ID, and registration time |
| `create-user EMAIL` | Creates a user (even when `REFMD_REGISTRATION=invite_only`); the user signs in via email code, passkey, OIDC, or an operator login code |
| `delete-user EMAIL [--force]` | Permanently deletes a user account (requires `--force` when shared workspaces exist) |
| `disable EMAIL` | Disables a user: sign-in, sessions, access tokens, and connections are refused. Other workspace members keep access and content stays encrypted |
| `enable EMAIL` | Re-enables a disabled user |
| `sign-out EMAIL` | Ends every active session and token for a user (for example, after a device is lost) |
| `clear-password EMAIL` | Clears a user's password login method |
| `change-email OLD_EMAIL NEW_EMAIL` | Changes a user's email address |
| `login-code EMAIL` | Issues a one-time login code for account login recovery |
| `workspaces [EMAIL]` | Lists all workspaces, or those belonging to one user |
| `delete-workspace WORKSPACE_ID` | Permanently deletes a workspace from the server |
| `usage` | Lists stored bytes per account and workspace with its creator |
| `retention` | Runs retention cleanup immediately instead of waiting for the daily schedule |
| `federation block SERVER [REASON]` | Dynamically blocks a remote federated server |
| `federation unblock SERVER` | Removes a server from the dynamic blocklist |
| `federation blocked` | Lists dynamically blocked remote servers and reasons |

## Helping a user recover login access

If a user loses every login method (password, passkey, SSO, and email access), issue a one-time login code:

```sh
docker compose exec refmd /app/bin/refmd eval 'Refmd.Release.admin()' login-code user@example.com
```

This restores access to the user's server login only. Encrypted workspace content still requires an already signed-in device or the user's recovery key (see [Threat Model](../architecture/security/threat-model.md)).
