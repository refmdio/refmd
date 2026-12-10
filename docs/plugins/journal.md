# Journal Plugin

The official journal, `org.refmd.journal`, keeps short entries, each with
the time it was written, in documents of its type `journal` (requirement
F-EXT-7). It is bundled with both clients, enabled by default for workspaces
(workspace administrators can toggle it in Workspace Settings → Plugins), and
runs inside the client like any plugin ([Plugins](../plugins.md)).

## 1. Capabilities

None. The journal reads and changes only the journal it shows, which its
view is given, and asks the client for the time and the local time zone
([Plugins](../plugins.md), sections 2.4 and 3). It never sees other
documents, and makes no network requests.

## 2. Use

**Open Journal** (available from the left-edge icon ribbon and the command
palette) and **New Journal** open or create a journal: in a folder from the folder's menu in the
file tree, at the top of the workspace from the tree's menu below its rows, and
in the folder shown from a new, empty tab or the command palette. It opens in
the journal's view:

- A search field, which narrows the entries as the user types.
- A box to write an entry in, with buttons that insert a tag, insert a task,
  or attach a file (**Attach file**), and **Save**, which adds it with the
  date and time on the device's clock, as Ctrl+Enter does. An entry may have
  several lines and Markdown, and words such as `#idea` are its tags.
- The entries, newest first, each in a card with the author and date/time it
  was written, its text (where its tags are highlighted and narrow the entries
  to their tag when clicked), threaded replies (stored collaboratively in the
  document's plugin data), and a menu that edits it, keeping its time, or
  deletes it. The view shows 200 entries at first and more on request.
- On the left, where the view is wide enough, how many entries and tags
  there are, on how many days, and how many today, over the activity of
  the last 15 weeks, a square a day, the fuller the more entries it has.
- On the right, where the view is wide enough, a month's calendar, whose
  days with entries are marked and narrow the entries to their day, and
  the tags by how often they are used; in a narrow view, the tags are
  above the entries.

## 3. Format

A journal's text is Markdown, which the view reads and changes in place,
so that entries written at once by several people merge as text does:

```markdown
## 2026-12-07

- 10:31 The newest entry of the day #idea
  and its second line
- 09:12 An earlier one

## 2026-12-06

- 18:40 Yesterday's entry
```

- A day is a heading `## YYYY-MM-DD`, newest first.
- An entry is a list item that starts with the time, `HH:MM`, newest first
  in its day; its later lines are indented by two spaces.
- A new entry goes first in its day's section, or in a new section before
  the older days. Deleting a day's last entry removes its heading.
- Other text, such as notes above the first day, is kept as it is.

An entry changed elsewhere while it is edited in the view is not
overwritten: saving says it was changed, and the view shows it as it is.
