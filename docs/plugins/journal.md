# Journal Plugin

The official journal, `org.refmd.journal`, keeps short entries, each with
the time it was written, in documents of its type `journal` (requirement
F-EXT-7). It is bundled with both clients, installed and turned on by
default, and runs inside the client like any plugin
([Plugins](../plugins.md)).

## 1. Capabilities

None. The journal reads and changes only the journal it shows, which its
view is given, and asks the client for the time and the local time zone
([Plugins](../plugins.md), sections 2.4 and 3). It never sees other
documents, and makes no network requests.

## 2. Use

**New Journal** creates a journal and opens it: in a folder from the
folder's menu in the file tree, at the top of the workspace from the
tree's menu below its rows, and in the folder shown from a new, empty tab
or the command palette. It opens in the journal's view:

- A box to write an entry in, and **Save**, which adds it with the date
  and time on the device's clock. An entry may have several lines and
  Markdown, and words such as `#idea` are its tags.
- How many entries, tags, and days there are, over the activity of the
  last 15 weeks, a square a day, the fuller the more entries it has, in
  the theme's colors.
- A search field and the tags, which narrow the entries shown.
- The entries, newest first, each in a card with the time it was written,
  Yesterday and the time, or the date and the time, and a menu that edits
  it, keeping its time, or deletes it. The view shows 200 entries at
  first and more on request.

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
