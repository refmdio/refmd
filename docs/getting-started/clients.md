# Clients

RefMD runs as a Web app, a native Desktop app, and a command-line tool (`refmd`). All three encrypt your data on the device and keep a local offline copy, so you can mix and match them on the same account.

## Comparison

| Client | Platforms | Best for | Where to get it |
| --- | --- | --- | --- |
| **Web App** | Modern desktop and mobile browsers | Zero-install access, phones/tablets, locked-down machines | Open your RefMD server URL (installable as a PWA) |
| **Desktop App** | Linux, macOS, Windows | Everyday writing, fast startup, system fonts, direct HTTPS/SSH Git sync | [GitHub Releases](https://github.com/refmdio/refmd/releases) |
| **CLI (`refmd`)** | Linux, macOS, Windows | Terminal workflows, shell scripts, and connecting AI agents via MCP | Bundled with Desktop, or standalone binary on [GitHub Releases](https://github.com/refmdio/refmd/releases) |
| **RefMD Companion** | Chrome, Edge, Brave, Firefox | Optional browser extension that lets Web plugins call external HTTPS APIs | [Chrome Web Store](https://chromewebstore.google.com/detail/iicffcahloghagglpipjgdnegbefpeod) · [Firefox Add-ons](https://addons.mozilla.org/firefox/addon/refmd-companion/) |

## Installing the Web app as a PWA

On desktop Chrome/Edge or mobile Safari/Chrome, open your RefMD server URL and choose **Install app** / **Add to Home Screen**. Once installed, RefMD launches in its own window and opens your local copy even when you are offline.

## Installing the Desktop app

1. Download the package for your operating system from [GitHub Releases](https://github.com/refmdio/refmd/releases).
2. Install and launch RefMD.
3. Enter your server address (for example, `https://app.refmd.io` or your self-hosted domain) and sign in.

The Desktop app includes the `refmd` CLI binary and all built-in plugins out of the box.

## Installing the CLI

If you installed the Desktop app, `refmd` is already included. To install the CLI standalone (for example, on a headless server), download the `refmd` binary for your platform from [GitHub Releases](https://github.com/refmdio/refmd/releases) and place it on your `PATH`.

See [Command-Line Client](../guides/cli.md) to sign in and start using `refmd`.

## Installing RefMD Companion (optional, Web only)

Browsers block cross-origin HTTPS requests to APIs that do not allow browser access. If you use a Web plugin that connects to an external service, install **RefMD Companion**:

- **Chrome, Edge, Brave, Vivaldi, Arc**: Install from the [Chrome Web Store](https://chromewebstore.google.com/detail/iicffcahloghagglpipjgdnegbefpeod).
- **Firefox**: Install from [Firefox Add-ons](https://addons.mozilla.org/firefox/addon/refmd-companion/), click the extension icon, and grant HTTPS access.
- **Self-hosted servers**: Open your RefMD tab, click the **RefMD Companion** toolbar icon, and click **Enable for this RefMD site**.

Desktop clients make HTTPS requests directly and do not need the extension. For manual unpacked installation, see [`extension/README.md`](../../extension/README.md).
