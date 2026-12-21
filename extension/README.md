# RefMD Companion Browser Extension

Zero-knowledge HTTPS bridge that lets RefMD Web plugins call non-CORS HTTPS APIs directly from your browser, without routing traffic through RefMD servers.

## Install

- **Chrome / Helium / Edge / Brave / Vivaldi / Arc**: [Chrome Web Store](https://chromewebstore.google.com/detail/iicffcahloghagglpipjgdnegbefpeod)
- **Firefox**: [Firefox Add-ons (AMO)](https://addons.mozilla.org/firefox/addon/refmd-companion/)

## Security Model

- **Allowed callers only**: Responds only to `https://app.refmd.io` by default, plus self-hosted RefMD origins you explicitly enable in the extension popup. Arbitrary websites cannot invoke the extension.
- **No cookies**: All requests run with `credentials: "omit"` and strip `Cookie`, `Origin`, `Referer`, `Host`, `Proxy-*`, and `Sec-*` request headers.
- **HTTPS only & same-origin blocked**: Rejects non-HTTPS targets, URLs with userinfo, and requests targeting the RefMD client's own origin.
- **Cross-origin redirect withholding**: If an upstream server redirects to a different origin, the response body is cancelled and returned as a `302` with `Location` so RefMD's plugin capability layer verifies the new origin's `network:{origin}` grant first.
- **Limits**: 30 s timeout and 64 MiB request/response body cap (matching the RefMD plugin specification).

## Local Installation (Unpacked)

### Chromium (Chrome, Helium, Edge, Brave, Vivaldi, Arc)

1. Open `chrome://extensions`.
2. Enable **Developer mode**.
3. Click **Load unpacked** and select this `extension/` directory.

`https://app.refmd.io` works immediately. For a self-hosted RefMD instance, open your RefMD tab, click the **RefMD Companion** icon, and click **Enable for this RefMD site**.

### Firefox

1. Run `mix refmd.extension` to build `dist/extension/refmd-extension-firefox-*.zip` (or unpack it to a temporary directory).
2. Open `about:debugging#/runtime/this-firefox` → **Load Temporary Add-on…** and select the generated `manifest.json`.
3. Click the **RefMD Companion** icon and click **Grant HTTPS access** (required by Firefox Manifest V3).

## Packaging for Store / Release Distribution

```bash
mix refmd.extension [--out DIR] [--version LABEL]
```

This creates archives for both browser families with zero Node.js dependencies:
- `refmd-extension-chromium-<version>.zip` (Chrome Web Store / Edge Add-ons)
- `refmd-extension-firefox-<version>.zip` (Firefox Add-ons / AMO)
