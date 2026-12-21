# Journal Plugin

The official journal plugin, `org.refmd.journal`, keeps timestamped short
entries in documents of its `journal` type ([Requirements](../../docs/requirements.md),
F-EXT-7). Its manifest declares `"scope": "both"`, and it is bundled and
enabled by default in workspace scope on both desktop and web clients
([Plugins](../../docs/plugins.md)).

## 1. Capabilities

None. The journal operates only on documents of its own `journal` type in the
active workspace (listing and creating journals for the workspace switcher and
reading/editing the open journal) and requests local time and time zone offset
from the host ([Plugins](../../docs/plugins.md), sections 2.4 and 3). It never accesses
other document types and makes no network requests.

## 2. Use

**Open Journal** (ribbon and command palette) and **New Journal** open or
create a journal document; the plugin also contributes a compact sidebar pane
(`journal-pane`) alongside any editor tab. The journal view provides:

- **Composer:** multi-line Markdown input with quick buttons for tags, GFM task
  items, and file attachments (button or drag-and-drop), saved via **Save** or
  `Ctrl+Enter` using the local clock.
- **Layouts:** Stream (virtualized, loading 500 entries per page), Moments,
  Gallery (masonry), Table (sortable), Calendar, and Chat (all non-stream
  layouts paginate at 40 entries per page).
- **Views & filters:** Tabs for **All**, **Pinned**, **Tasks**, **Archived**,
  **Trash** (soft-delete with restore/purge/empty), and **Daily Review**; live
  search, saved filter queries, content-type filters, and a collapsible /
  pinnable hierarchical tag tree.
- **Multi-journal switcher:** Sidebar switcher to jump between workspace
  journals or create a new journal when editable.
- **Entries:** Newest first, with clickable tag filters, editable time and
  body, collaborative threaded replies (stored in document plugin data), and
  author attribution (shown automatically when multiple distinct authors have
  written entries).
- **Activity & calendar:** 15-week activity heatmap, summary counters, and a
  monthly calendar highlighting days with entries.

## 3. Format

A journal's text is plain Markdown edited in place, so concurrent entries from
multiple devices merge cleanly:

```markdown
## 2026-12-07

- 10:31 The newest entry of the day #idea
  and its second line
- 09:12 An earlier one

## 2026-12-06

- 18:40 Yesterday's entry
```

- A day is a heading `## YYYY-MM-DD`, newest first.
- An entry is a list item starting with `HH:MM`, newest first within its day;
  continuation lines are indented by two spaces.
- A new entry is inserted first in its day's section, or in a new section above
  older days. Deleting a day's last entry removes its heading.
- Non-journal text above the first day heading is preserved untouched.

Concurrent edits to an entry while it is open in the editor are detected on
save rather than overwritten.
