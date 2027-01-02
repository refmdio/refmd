# Themes

This document specifies how the desktop and web clients can be themed:
the theme package, the names of the interface's parts that themes can style,
the stylesheet language, and the rules that keep themed clients usable and
safe. The requirements are F-APP-1 to F-APP-5 of
[Requirements](../architecture/requirements.md).

## 1. Overview

A theme is data. It contains no code, so it needs no capabilities and runs
nothing. A theme can:

1. set the design tokens of the interface: colors, fonts, radii, shadows,
   and the colors of highlighted code (section 3);
2. style and lay out named parts of the interface and of documents with
   stylesheet rules (sections 4 and 5);
3. declare settings that users adjust, such as an accent color (section 6);
4. bring its own fonts and background images (section 7).

A client applies one theme at a time. Themes take effect in both clients alike.
Besides the themes the user installs, the clients include their default theme,
a high-contrast theme, and the themes that GPUI Kit publishes, such as
Catppuccin, Gruvbox, Solarized, and Tokyo Night, as published with the version
of GPUI Kit the clients use. A theme with several dark variants is offered once
for each, with its light variant; a theme of one mode is used in light and dark
alike.

## 2. Theme Packages

A theme package is a ZIP archive with the extension `.refmd-theme`, of at
most 20 MiB, holding:

| Path | Content | Required |
| --- | --- | --- |
| `theme.json` | The manifest and design tokens (section 3) | Yes |
| `style.css` | Stylesheet rules (sections 4 and 5) | No |
| `fonts/` | OpenType or TrueType font files, `.otf` or `.ttf` (section 7) | No |
| `images/` | PNG, JPEG, or WebP images (section 7) | No |

A package holds at most 256 entries and 64 MiB once unpacked. It is a ZIP
archive on one disk, without encryption or ZIP64 records, whose entries are
stored or deflated, each checked against its CRC-32. The files of `fonts/`
and `images/` sit directly in their directory, with names of at most 128
characters made of ASCII letters, digits, spaces, `.`, `-`, and `_`, not
starting with `.`. Any other entry, an entry outside these paths, a path with
`..`, a repeated entry, or an entry compressed more than 100 times makes the
package invalid. The manifest and the stylesheet are UTF-8 text of at most
1 MiB each.

The manifest names the theme:

```json
{
  "id": "org.example.nord",
  "name": "Nord",
  "version": "1.2.0",
  "author": "Example",
  "names": 1,
  "themes": [ ... ],
  "settings": [ ... ]
}
```

- `id` identifies the theme, as for plugins: a reverse domain name of at
  most 255 bytes.
- `names` is the version of the list of names (section 4.3) that the
  stylesheet was written for.
- `themes` holds one to sixteen design token sets (section 3), typically a
  light and a dark one.
- `settings` declares user settings (section 6).

## 3. Design Tokens

The entries of `themes` use the theme format of GPUI Kit, the component
library of the clients: a name, a mode (`light` or `dark`), fonts and their
sizes, the radius of controls, shadows, about 180 named colors of
components and states, and a `highlight` section for syntax highlighting in
the format Zed uses. A package with both a light and a dark entry follows
the system's appearance unless the user chooses one.

Tokens cover everything that GPUI Kit draws, including the inside of its
components, such as buttons, inputs, menus, and lists. Stylesheet rules do
not reach inside components (section 4).

### 3.1 Code

Code is highlighted in one set of colors wherever it shows: in the code
blocks of the view and of rendered editing, and in plain Markdown, whose
headings, emphasis, links, lists, and code are kinds of code too. A
code block is highlighted by the language its opening fence names, by name
or file extension, such as `bash`, `sh`, `python`, `py`, `rust`, or `rs`; a
block of a language the client does not know, or of none, is not. A code
block shows no label for its language: its colors show it.

The colors are the `syntax` entries of the `highlight` tokens, by kind, each
with a `color` and, if wanted, a `font_style` (`italic`) and a
`font_weight` (`100` to `900`):

```json
"highlight": {
  "syntax": {
    "keyword": { "color": "#cf222e" },
    "comment": { "color": "#616a75", "font_style": "italic" },
    "title": { "color": "#0550ae", "font_weight": 700 }
  }
}
```

| Kind | Code |
| --- | --- |
| `comment`, `comment.doc` | Comments, and documentation comments |
| `keyword`, `operator`, `preproc` | Keywords, operators, and imports and directives |
| `string`, `string.escape`, `string.regex` | Strings, their escapes, and regular expressions |
| `number`, `boolean`, `constant` | Numbers, `true` and `false`, and other constants |
| `variable`, `variable.special`, `property` | Variables, `self` and `this`, and properties and keys |
| `function`, `type`, `label` | Functions, types, and labels |
| `tag`, `attribute` | Tags of markup and their attributes |
| `punctuation`, `punctuation.bracket`, `punctuation.delimiter` | Punctuation, brackets, and separators |
| `title`, `emphasis`, `emphasis.strong`, `link_uri`, `text.literal`, `punctuation.list_marker` | Markdown's headings, emphasis, strong emphasis, link addresses, code, and list items, whose markers are `punctuation` |

A kind left out is drawn in the color of the text around it. Other names of
the token format are accepted and not used. A configuration without
`highlight` takes the code colors of the client's default theme for its
mode. Code blocks are drawn on the `muted` token, and plain Markdown on the
page; its line numbers take `muted.foreground`, and `foreground` on the
caret's line. Stylesheet rules can set all of these (sections 4.3 and 5).

## 4. Stylesheet

### 4.1 Selectors

`style.css` uses a subset of CSS. A rule's selector names parts of the
interface (section 4.3) or of documents (section 5):

| Selector | Matches |
| --- | --- |
| `sidebar` | the part named `sidebar` |
| `sidebar tree-item` | a `tree-item` anywhere inside `sidebar` |
| `tab-bar > tab` | a `tab` directly inside `tab-bar` |
| `tree-item:selected` | a `tree-item` in the selected state |
| `heading[level="2"]` | a part with that attribute |
| `a, b` | either selector |

The states are `:hover`, `:active`, `:focus`, `:focus-visible`,
`:selected`, `:disabled`, and `:checked`, where a part has them: a tree item
or a tab is `:selected` when it is the open one, and a pane is `:focus` when
it has the focus. Tree items and tabs are components of the client: rules
style them, but their hovered, pressed, and selected looks keep the
background and text color of the design tokens (`sidebar.accent.*`,
`tab.active.*`, and the like), and a selected tab keeps the tokens' borders.
Rules with `:selected` apply their other properties. `:hover` and `:active`
rules apply to parts the client draws itself; parts that do not respond to
the pointer do not take them. The editor
and its contents also match `[mode="source"]`, `[mode="rendered"]`, or
`[mode="preview"]`. Specificity and order decide between rules as in CSS. The
universal selector, sibling combinators, and other pseudo-classes and
pseudo-elements are not supported; a rule that uses them is ignored.
Inside plugin views, selectors may also name classes (`.card`) and
identifiers (`#entries`), test that an attribute is present (`[draggable]`),
and leave out the name before them (section 10).

`@media (prefers-color-scheme: dark)` and `light` select rules by the
appearance in use; other media queries, nested `@media`, other at-rules such
as `@import` and `@font-face`, and rules nested inside rules are ignored.

Custom properties (`--accent: #5e81ac`) and `var(--name)` or `var(--name,
fallback)` are supported. As in CSS, a part inherits the custom properties of
the parts it is inside, and a custom property that uses `var()` is resolved
where it is declared. The variables of settings (section 6) take precedence
over the stylesheet's own.

Every design token of the theme in use (section 3) is a variable as well,
after the theme's tokens are applied, and the contrast of section 8 where it
is kept:
each color key of the token format as `--` followed by the key with dots
replaced by hyphens, such as `var(--primary-background)`, `var(--border)`,
or `var(--muted-foreground)`, and `--font-family`, `--mono-font-family`,
`--font-size`, `--radius`, and `--radius-lg`, and the code colors of section
3.1 as the tokens give them, as `--syntax-` and the kind with dots and
underscores replaced by hyphens, such as `var(--syntax-keyword)` or
`var(--syntax-comment-doc)`. Rules that use them follow whichever theme is
in use. The stylesheet's own custom properties can
override them for the parts they apply to. A declaration whose variables cannot be resolved,
as with an undefined variable without a fallback or a variable that refers to
itself, has no effect, as does one whose substitution exceeds its budget:
at most 256 `var()` per value, 4,096 per part, and 4,096 characters per
substituted value.

### 4.2 Properties

Rules can set every property the clients can apply to a part:

| Group | Properties |
| --- | --- |
| Color and background | `color`, `background` (`background-color`): a color, a `linear-gradient()`, or for areas an image (section 7); `opacity` |
| Text | `font-family`, `font-size`, `font-weight`, `font-style`, `line-height`, `text-decoration`, `text-align`, `white-space` (`normal`, `nowrap`), `text-overflow` (`clip`, `ellipsis`), `line-clamp` |
| Borders and shadows | `border`, `border-top` … `border-left`, `border-width` and its sides, `border-color`, `border-style` (`solid`, `dashed`), `border-radius`, `box-shadow` |
| Box | `padding` and its sides, `margin` and its sides, `width`, `height`, `min-width`, `min-height`, `max-width`, `max-height`, `aspect-ratio` |
| Layout | `display` (`flex`, `block`, `grid`, `none`), `visibility`, `overflow`, `overflow-x`, `overflow-y`, `position` (`relative`, `absolute`), `inset`, `top`, `right`, `bottom`, `left`, `gap`, `row-gap`, `column-gap`, `flex`, `flex-direction`, `flex-wrap`, `flex-grow`, `flex-shrink`, `flex-basis`, `align-items`, `align-self`, `align-content`, `justify-content` |
| Pointer | `cursor` |

Values are taken as written, as CSS takes them: a value CSS rejects, such as
a negative width or padding, leaves the declaration out, and opacity outside
0 to 1 is taken as the nearest. Colors are hexadecimal (`#rgb`, `#rgba`,
`#rrggbb`, `#rrggbbaa`), `rgb()`, `rgba()`, `hsl()`, `hsla()`, the named
colors of CSS, or `transparent`. Lengths are in `px`, `rem` (16 pixels), or
`%`, and sizes, margins, and offsets can be `auto`. Font sizes and line
heights in pixels follow the user's zoom. A `linear-gradient()` has an angle
or a side (`to right`) and exactly two color stops. A shadow is `[inset] x y
[blur [spread]] [color]`; without a color it uses the text color.
`!important` is accepted and has no effect. Other properties are ignored and
reported in the theme's details. The limits of section 8 apply.

### 4.3 Names

The parts of the interface that rules can name form a versioned list. A
version may add names; a name is renamed or removed only in a new version,
and clients keep accepting the names of the previous version for at least
one major release. Rules with unknown names are ignored, and the client
reports them in the theme's details, with the selectors, properties, values,
and at-rules it ignored.

Version 1:

| Name | Part |
| --- | --- |
| `window` | The window's background |
| `sidebar`, `sidebar-header`, `tree`, `tree-item` | The left sidebar, or the right one (`[side="right"]`), a sidebar's header with its views, the document tree, and its items (`[kind="folder"]` or `[kind="document"]`) |
| `workspace-switcher` | The foot of the left sidebar, with the workspace menu and the settings |
| `ribbon` | The bar of commands at the window's left edge |
| `tab-bar`, `tab` | The tabs of a pane |
| `pane`, `pane-header` | A pane and its header with the mode buttons |
| `editor` | The editor of a document, with `[mode]` |
| `line-number` | The line numbers of plain Markdown, which take `color`, `font-family`, and `font-size` |
| `status-bar` | The status bar |
| `command-palette` | The command palette |
| `dialog` | Dialogs: the settings and a workspace's dialog of pages, a document's history, notifications, and confirmations |
| `panel` | Panels such as members, sharing, history, and comments |
| `notification`, `banner` | Notifications and banners |
| `comment`, `presence-caret`, `presence-selection` | Comments and other editors' carets and selections |

## 5. Documents

Rules also style the rendered parts of documents, in rendered editing and
preview:

| Name | Part |
| --- | --- |
| `content` | The document as a whole |
| `heading` | A heading, with `[level="1"]` to `[level="6"]` |
| `paragraph`, `list`, `list-item`, `task` | Paragraphs, lists, items, and task items (`:checked`) |
| `blockquote` | A block quote |
| `code-block`, `code` | Code blocks and inline code |
| `syntax` | A kind of highlighted code, with `[kind]` as section 3.1 names it |
| `table`, `table-header`, `table-cell` | Tables |
| `link` | Links |
| `rule` | Horizontal rules |
| `image` | Images |
| `attachment` | Cards of attached files that aren't images, with their actions and the preview of text files |
| `diagram`, `formula` | Blocks rendered by plugins, such as Mermaid and mathematics |
| `properties` | A document's properties, from its front matter |

In rendered editing, each block of the document is its own part, so every
property applies to it. The preview shows the document as one view, so that
a selection can cross blocks; there, `content`, `properties`, `code-block`, `code`,
`blockquote`, `table`, `table-header`, `table-cell`, `image`, `attachment`,
`diagram`, and `formula` take every property, and `heading` takes `font-size` per level. In
both, `link`, `list-item`, and `task` are drawn by the Markdown view inside
a block, which offers no place for rules on them yet; they follow the design
tokens instead (`link`, `link.hover`, and `muted.foreground`, and checked
tasks the link color). `presence-caret` and `presence-selection` are drawn
in each person's color, which tells people apart; themes choose those colors
with the tokens `chart.1` to `chart.5`. The theme's details list rules for
these parts as not applied yet.

`syntax` takes `color`, `font-weight`, and `font-style`, over the code
colors of the tokens, as in `syntax[kind="keyword"] { color: var(--accent) }`
with a setting's accent (section 6). Its colors are the same wherever code is
highlighted, so its rules match it on its own: a selector that puts it inside
another part does not match. `code-block` sets the look of code blocks,
background and font included, in the view and in rendered editing. Plain
Markdown shows the Markdown text and is styled through `editor[mode="source"]`,
`line-number`, and `syntax`.

## 6. Settings

A theme may declare settings that users adjust in the client's appearance
preferences, each bound to a custom property:

```json
"settings": [
  { "id": "accent", "label": { "en": "Accent", "ja": "アクセント" },
    "type": "color", "default": "#5e81ac" },
  { "id": "content-width", "label": { "en": "Line width", "ja": "行の幅" },
    "type": "choice", "default": "normal",
    "options": { "narrow": "38rem", "normal": "46rem", "wide": "60rem" } }
]
```

The types are:

- `color`, whose `default` is a color (section 4.2);
- `number`, with `min`, `max`, an optional `step`, a `unit` (none, `px`,
  `rem`, `%`, or `deg`), and a `default` in the range; values are clamped to
  the range and rounded to the step;
- `choice`, with `options` naming each option's value, and the name of the
  `default` option;
- `toggle`, with the values `off` and `on`, and a `default` of `true` or
  `false`.

A setting's value is the variable `--{id}`; identifiers are lowercase
letters, digits, and hyphens, starting with a letter. Values in CSS text are
at most 256 characters on one line, without `;`, `{`, or `}`. Labels are
given per language, by language tag, with English required and used as the
fallback. A theme declares at most 32 settings, a choice at most 16 options;
a manifest whose settings are not as described is invalid. Settings are kept
per device and per theme, are restored to their defaults on request, and are
reset when the theme is replaced.

## 7. Fonts and Images

Font files in `fonts/` are added to the client's fonts when the theme is in
use and can be named in `font-family` and in the tokens' font families. They
are OpenType or TrueType, the formats every client's text system reads.
Each font is read in full and written out again with all of its glyphs
before any text system sees it, and only the written-out font is used; its
OpenType layout tables, such as ligatures and kerning, are not kept. A font
that cannot be read in full, or that takes the name of a face the client
bundles (IBM Plex Sans, IBM Plex Mono, Noto Sans JP) or of a system alias,
makes the package invalid. A theme may describe its
fonts in the manifest (`"fonts": [{ "file", "family", "license" }]`, with
`family` and `license` optional), and the client shows the licenses given in
the theme's details. Fonts stay
available until the client restarts, since text systems do not remove fonts.

Images in `images/` can be the background of the areas `window`,
`sidebar`, `editor`, and `content`, as
`background: url("images/name.webp") cover` (or `contain`, or `repeat`),
behind their content; `repeat` tiles the image at its own size. Each image
is a single frame of the kind its extension names, at most 16 megapixels;
images are checked from their headers before anything decodes them, as
attachments are, and an image that fails makes the package invalid.

## 8. What Themes Cannot Do

Themes are free to change how the interface looks and is laid out. They are
limited only where a theme could otherwise harm the user:

- **Run code, contact the network, or read documents.** A theme is data. It
  loads nothing but the images and fonts of its own package, so installing
  one cannot leak or change anything.
- **Exceed the package limits** of section 2 (size, entries, unpacked size,
  compression ratio, plain file names inside the package) or the image
  limits of section 7, checked before anything is decoded, or **bring a font
  as it came**: fonts are read in full and written out again (section 7).
  Otherwise a package could exhaust memory, reach files outside itself, or
  reach the platform's font code with a hostile font, and a font named after
  a bundled face could replace it.
- **Restyle the client from a plugin.** A plugin's stylesheet styles only its
  own views (section 10), so that a plugin cannot alter the client's own
  interface.
- **Make styles take unbounded work.** `var()` substitution has a budget per
  value and per part (section 4.1).
- **Hide or disguise what protects the user.** The warning that history has
  forked, verification codes and safety numbers, device enrollment codes, the
  recovery key, plugins' permission and network prompts and the pages that
  hold them, the warnings before a document is exported or published as
  plain text, sign-in, and the confirmations to replace or uninstall a theme
  are drawn in colors of their own: the theme's colors, raised to the
  contrast of requirement 2.5, and in the faces the client bundles, which no
  theme font can replace. Rules cannot hide, cover, move, resize, fade, or
  change the text of these parts, nor of the window that holds the fork
  warning, which spans the window above everything else and is painted
  last. The fields, checkboxes, and switches of these parts draw from the
  design tokens, so while a protected dialog, page, or confirmation, or the
  sign-in screen, is shown, the theme's colors are raised to the minimum
  contrast, and they return when it closes; the focus ring is kept at 3:1 in
  every theme. Otherwise a
  theme could hide a security warning or fake a confirmation.

The client measures the contrast of every theme's colors and of the colors
its rules set, against the backgrounds they are drawn on (4.5:1 for text,
3:1 for large text, borders of controls, and focus indicators), and lists
the shortfalls in the theme's details. Highlighted code is measured against
the code blocks, as the tokens and the rules draw them, and against plain
Markdown's background: one set of colors serves both, so a theme that draws
code blocks dark on a light page, or the reverse, falls short on one of them.
Text on buttons is measured on the
fills the buttons are painted with, at rest, hovered, and pressed, as they
appear over the window: the soft fills of danger, warning, success, and info
buttons, and the tints of outline buttons, included. With the appearance setting
"Enforce minimum contrast", off by default, it raises them for any theme.
Apart from the protected parts and the focus ring, a theme's colors are used
as the theme gives them.
The default and high-contrast themes meet these ratios, and the
high-contrast theme's code colors reach 7:1. The themes GPUI
Kit publishes keep their colors as published, and their shortfalls are
listed in their details as an installed theme's are.

A theme that makes the interface hard to use can always be turned off: the
command palette offers "Use the default theme", and starting the desktop
client with `--default-theme`, or opening the web client with
`?theme=default`, starts it with the default theme.

## 9. Installation

Themes are installed like plugins ([Plugins](plugin-api.md), section 8):

- from a file, or from an HTTPS address (or loopback `http://localhost` /
  `127.0.0.1` / `[::1]` during local development), whose package is recorded
  with its SHA-384 hash; the web client downloads without credentials, so the
  address must allow the client's origin to read it (CORS);
- from the command line via `refmd theme <list|install|use|remove>`
  ([Command-Line Client](../guides/cli.md), section 2);
- an update is offered when the package at the recorded address changes;
- a package from another source that claims an installed theme's `id` is not
  an update: the client offers to replace the installed theme, which resets
  its settings;
- uninstalling removes the package and its settings.

When signed in on a full device, the user's appearance preferences (selected
theme, light/dark/system mode, contrast enforcement, ribbon visibility, and
per-theme custom settings) and the active custom `.refmd-theme` package (up to
2 MiB) synchronize end-to-end encrypted across the account's full devices via
`AccountPreferences` ([Local storage](../architecture/local-storage.md), section 4), automatically
installing and applying the theme on other full devices. Larger local packages
(between 2 MiB and the 20 MiB local installation limit) remain device-local.
All cached theme packages are isolated per account, are never shared through
workspaces, and are deleted for that account on sign-out or device revocation
while the interface resets to the default theme.

## 10. Plugin Views

Plugin views ([Plugins](plugin-api.md), section 5) are markup that the client
draws with its own interface engine, so tokens apply to them as to the rest
of the interface, and the client's default stylesheet for their elements is
written with the tokens' variables. Their parts are styled as follows:

- Every view is a `plugin-view` part with the attribute `id`, the plugin's
  identifier: `plugin-view[id="org.example.kanban"]`.
- Inside it, rules name the view's elements as a plugin's own stylesheet
  does: by element, class, identifier, and attribute, as
  `plugin-view[id="org.example.kanban"] .card` or
  `plugin-view[id="org.example.kanban"] h2`. These names are not checked
  against the vocabulary of section 4.3, and they match only inside the
  plugin's views; a plugin's classes are its own, and its author documents
  the ones themes may rely on.

A plugin's stylesheet uses the language of section 4 with the additions of
[Plugins](plugin-api.md), section 5.6, and applies only to the plugin's views,
without a prefix. Rules apply in this order, later ones winning: the client's
default stylesheet, the plugin's stylesheet and `style` attributes, the
theme's rules, and the theme's settings. The limits and contrast measurement
of section 8 apply to plugin views as well.

Plugins should style their views with the design token variables of
section 4.1 rather than with fixed colors, so that their views follow every
theme, including the high-contrast theme. Fixed colors are allowed; their
contrast is measured like a theme's.
