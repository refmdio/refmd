# Writing & Search

RefMD is built around plain Markdown files stored locally on your device and synced automatically across your devices.

## Editor modes

Switch modes from the editor toolbar or the Command Palette (`Ctrl+P` / `Cmd+P`):

- **Rendered editing**: Formats headings, callouts, checklists, tables, links, math, and diagrams inline while revealing raw Markdown on the line your cursor is on.
- **Plain Markdown**: Edits raw Markdown source directly.
- **Split view**: Shows raw Markdown and rendered preview side by side.
- **View** (read-only): Prevents accidental edits while reading.

## Supported Markdown features

- **Standard Markdown & GitHub Flavored Markdown**: Headings, bold, italic, strikethrough, blockquotes, tables, footnotes, horizontal rules, task lists (`- [ ]` / `- [x]`), and fenced code blocks with syntax highlighting and a copy button.
- **Callouts**: Highlighted alert blocks using `> [!NOTE]`, `> [!TIP]`, `> [!IMPORTANT]`, `> [!WARNING]`, or `> [!CAUTION]`.
- **Wiki links & backlinks**: Type `[[` to link to another note in the same workspace with autocomplete. Open the backlinks panel to see every note that links to the current one.
- **Tags**: Write inline tags such as `#project` or nested tags such as `#project/roadmap`, or list tags in YAML frontmatter.
- **Attachments**: Drag and drop or paste images and files directly into a note. Files are encrypted on your device before upload.
- **Math & diagrams**: Render LaTeX formulas (`$...$` / `$$...$$`) and `mermaid` code blocks automatically via the built-in Math and Mermaid plugins.

## Neovim mode

If you prefer modal editing:

1. Open **Settings → Features**.
2. Enable **Neovim**.

Normal, visual, and insert motions, counts, registers, and undo work directly in the editor.

## Organizing notes

- **Workspaces**: Keep personal, team, or project notes separate. Click the workspace switcher at the bottom-left of the sidebar to switch workspaces or create a new one.
- **Folders**: Create nested folders from the sidebar toolbar and drag notes between folders.
- **Trash**: Deleted notes and folders move to the workspace **Trash** and can be restored until the workspace's retention period expires.

## Search and navigation

- **Command Palette** (`Ctrl+P` / `Cmd+P`): Jump to any document, switch workspaces, or run commands without leaving the keyboard.
- **Full-Text Search** (`Ctrl+Shift+F` / `Cmd+Shift+F`): Search titles, body text, tags, folders, frontmatter properties, dates, and `/regex/` patterns. Search runs locally on your device, so it works offline too.

## Version history

Every document keeps a local and synced revision history:

1. Open the **History** panel from the document toolbar.
2. Select a past revision to inspect what changed.
3. Click **Restore this version** if you want to revert the document to that revision.

## Working offline

Because RefMD keeps a full encrypted copy of your workspaces on your device, you can read, search, create, and edit notes without an internet connection. When you reconnect, your changes sync and merge automatically with edits made on other devices or by teammates.
