# Plugins, Themes & Languages

RefMD includes built-in plugins for databases, whiteboards, daily journals, slides, math, diagrams, PDFs, and document export, plus customizable themes and 6 interface languages.

## Built-in plugins

All 8 official plugins run inside a strict sandbox on both Desktop and Web:

| Plugin | What it does |
| --- | --- |
| **Bases** | View and filter notes as structured tables, Kanban boards, or cards using YAML frontmatter |
| **Canvas** | Infinite whiteboard for arranging cards, notes, and connecting arrows |
| **Journal** | Daily note stream with an activity heatmap, tag tree, review mode, and quick capture |
| **Slides** | Turn a Markdown note into a slide deck with speaker notes and HTML export |
| **Math** | Render inline (`$...$`) and display (`$$...$$`) LaTeX mathematical formulas |
| **Mermaid** | Render flowcharts, sequence diagrams, Gantt charts, and graphs from `mermaid` code blocks |
| **PDF** | View PDF attachments inline with page navigation |
| **Converter** | Export Markdown notes to HTML, PDF, DOCX, EPUB, or plain text |

## Managing and installing plugins

1. Open **Settings → Personal plugins**.
2. Toggle built-in plugins on or off, or inspect the permissions (capabilities) each plugin has been granted.
3. To install a third-party plugin, click **Install → From file…** (or **From address…**), select the `.wasm` plugin, and review the permissions it requests before approving.

Plugins never have unrestricted access to your files or network—every capability (reading a workspace, calling a specific external domain, etc.) must be explicitly approved by you.

> **Using network plugins on the Web**: If a Web plugin needs to call an external HTTPS API that does not send browser CORS headers, install the optional [RefMD Companion](../getting-started/clients.md#installing-refmd-companion-optional-web-only) browser extension.

Want to write your own plugin? See [Plugin Quickstart](../developers/plugin-quickstart.md).

## Themes

Open **Settings → Appearance** to switch between:

- Default **Light** and **Dark** themes
- **High Contrast**
- Built-in community palettes: **Catppuccin**, **Gruvbox**, **Solarized**, and **Tokyo Night**
- Custom themes installed by you (see [Themes](../developers/themes.md) for creating custom theme packages)

## Languages

Open **Settings → Appearance** to choose your interface language:

- **System** (automatically follows your OS or browser language)
- **English**
- **Deutsch** (German)
- **Français** (French)
- **日本語** (Japanese)
- **한국어** (Korean)
- **简体中文** (Simplified Chinese)

Server sign-in and account pages also include a language switcher in the page footer.
