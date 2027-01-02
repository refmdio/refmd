# Publishing to the Web

Publishing turns any RefMD document into a fast, standalone public web page that anyone can read in a browser—no RefMD account required.

> **Privacy note**: Publishing intentionally uploads a **plaintext** snapshot of the current document to the server so it can be served publicly. Future edits to your note remain private and encrypted until you publish again.

## Publish a document

1. Open the document you want to publish.
2. Click **Share** in the top-right toolbar.
3. Under **Publish to the web**, click **Publish…**.
4. Review the confirmation message (which notes that the page will be public and uses your current theme) and click **Publish**.
5. Click **Copy address** to share the public URL.

You can also publish from the terminal with `refmd publish`—see [Command-Line Client](cli.md).

## What is included on a published page

- **Rendered Markdown**: Headings, tables, task lists, callouts, syntax-highlighted code blocks, and embedded images.
- **Math & diagrams**: Formulas and Mermaid diagrams are rendered cleanly for visitors.
- **Table of contents**: Automatically generated when the document has multiple headings.
- **Link previews & feeds**: Open Graph metadata and preview cards (`og:image`), plus RSS (`/feed.xml`) and sitemap (`/sitemap.xml`) support.
- **Theme styling**: Matches the theme active when you publish.

## Update or unpublish a page

- **Update after editing**: Open **Share → Publish to the web** and click **Publish again…** to push a fresh snapshot.
- **Take offline**: Click **Withdraw** in the same section. The public URL immediately returns a 404 page, while your private encrypted note remains untouched in your workspace.

## Custom publication domain (self-hosted servers)

Server operators can serve published pages from a separate domain (for example, `pages.example.com`) using `REFMD_PUBLICATION_URL` to isolate public pages from the main RefMD app domain. See [Install with Docker Compose](../self-hosting/install.md) and [Configuration](../self-hosting/configuration.md).
