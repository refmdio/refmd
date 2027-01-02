# Devices & Recovery

Because RefMD encrypts your notes on your device before syncing them, signing in on a new device requires transferring your encryption keys safely. This page explains how device approval, recovery keys, and device management work.

## How adding a new device works

Signing in on a second device (another browser, a desktop app, or the CLI) happens in two steps:

1. **Sign in to the server** with your email, passkey, password, or SSO provider.
2. **Unlock your encryption keys** by approving the new device from an already signed-in device—or by entering your recovery key.

Until step 2 is completed, the new device is signed in to your account but cannot decrypt your workspaces yet, so your notes will not appear.

## Approve a new device from an existing device

This is the fastest and safest way to add a device:

1. Sign in on the **new device**. It shows an **"Add this device to your account"** screen with **seven emoji**.
2. Open RefMD on a device that is **already signed in** (your desktop app or an active browser tab).
3. An approval prompt appears with the new device's name and seven emoji.
4. Check that all **seven emoji match in the same order** on both screens, then click **Approve**.
5. Within a few seconds, the new device receives your encrypted keys and begins syncing your workspaces.

> If you are approving a CLI or AI tool, you can choose **Limited access** and pick only the specific workspaces that device is allowed to read or edit. See [AI Agents (MCP)](../guides/ai-agents.md).

## Restore a device with your recovery key

Use your recovery key when no other signed-in device is available (for example, after replacing a lost laptop or clearing browser data):

1. Sign in on the new device.
2. On the approval screen, click **Use recovery key instead**.
3. Paste your saved recovery key and click **Restore account**.

Your workspaces will decrypt and sync automatically.

## Manage and revoke devices

Open **Settings → Account → Manage devices…** (or run `refmd device list` in the CLI) to see every device connected to your account.

- **Revoking a limited-access device** (such as an AI/MCP device) takes effect immediately.
- **Revoking a full device** (such as a lost laptop) requires your recovery key so an attacker with temporary access to a single device cannot lock you out.
- **Sign out all devices** (in **Settings → Account**) ends all active sessions across every device immediately.

## If you lose your recovery key

- **Still signed in on at least one device**: Your notes are safe. Keep that device signed in and add a backup device so you do not lose access.
- **Lost all devices and the recovery key**: Neither RefMD nor a server administrator can decrypt existing workspaces. If you lose access to your login methods as well, a server administrator can issue a one-time login code to regain account access, but encrypted content cannot be recovered without a device or recovery key.
