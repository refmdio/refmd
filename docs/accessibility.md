# Accessibility Evaluation

This document records an evaluation of RefMD against the success criteria of
WCAG 2.2 at levels A and AA, as requirement 2.5 of
[Requirements](requirements.md) asks. It covers three user interfaces:

- the **desktop client**, built with GPUI and GPUI Kit, which exposes its
  interface to platform assistive technology through AccessKit;
- the **web client**, the same interface drawn into a canvas in the browser;
- the **server pages**, HTML pages the server renders: sign-in, the login
  code, the consent to a client, and the error pages.

For the desktop client, WCAG is applied to software as WCAG2ICT describes:
the window takes the place of a page.

## 1. Method

- **Automated checks of the desktop client** run with GPUI Kit's headless
  user interface tests, which observe the same accessibility properties that
  the platform adapters receive. They are part of the test suite
  (`crates/app/src/desktop/accessibility_tests.rs`):
  - every control on every screen and dialog has a name;
  - the workbench, documents, workspaces, the command palette, and dialogs
    can be used with the keyboard alone, and focus returns after a dialog;
  - text and controls have enough contrast in the light and dark themes;
  - controls are at least 24 by 24 pixels, and at 320 and 640 pixels wide
    and with text at twice its size, no control leaves the window.
- **The web client** was loaded in headless Chromium (WebGL rendering), at
  1280 by 800, at 320 CSS pixels wide, and at 200 % zoom, and its
  accessibility tree was read with the Chrome DevTools Protocol
  (`Accessibility.getFullAXTree`).
- **The server pages** were loaded in headless Chromium on a development
  server. A script computed the contrast of every text, the size of every
  target, the width of the page at 320 CSS pixels and at 200 % zoom, the
  page with user text spacing applied, and the focus indicator of each
  control reached with the Tab key, and read the accessibility tree. The
  consent page was reached by creating an account and starting a client's
  sign-in. Error pages were read from their templates, since the development
  server shows its debugging page instead.
- **The desktop client with a screen reader:** the release build on Linux,
  with Orca, going through the screens from sign-in to editing a document
  with the keyboard alone, while an AT-SPI client read the accessibility
  tree and its events (section 4.1).
- **Manual review** covered the remaining criteria from the code and the
  documents.

Not done: testing with VoiceOver on macOS, with NVDA and Narrator on
Windows, and on touch devices. Results marked *not verified* need them.

## 2. Summary

| Interface | Result |
| --- | --- |
| Desktop client | Passes the criteria evaluated. Read with Orca on Linux; not verified with VoiceOver, NVDA, or Narrator (section 4). |
| Web client | **Does not conform.** The browser receives no accessibility tree: assistive technology finds only a canvas and a text field (section 5). |
| Server pages | Passes the criteria evaluated (section 6). |

Requirement 2.5 is therefore not yet met.

## 3. Results by Success Criterion

Pass, Fail, N/A (not applicable), or NV (not verified).

| Criterion | Desktop | Web client | Server pages |
| --- | --- | --- | --- |
| 1.1.1 Non-text Content | Pass: icon buttons and images have names; plugin images use their `label` | Fail (5) | Pass |
| 1.2.1–1.2.5 Time-based Media | N/A | N/A | N/A |
| 1.3.1 Info and Relationships | Pass: roles of controls, trees, tabs; section headings are headings | Fail (5) | Pass (6) |
| 1.3.2 Meaningful Sequence | Pass: reading order follows layout | Fail (5) | Pass |
| 1.3.3 Sensory Characteristics | Pass | Pass | Pass |
| 1.3.4 Orientation | Pass: not locked | Pass | Pass |
| 1.3.5 Identify Input Purpose | N/A: no fields about the user; sign-in is on server pages | N/A | Pass: email fields declare `email` or `username`, password fields their kind |
| 1.4.1 Use of Color | Pass: states have text or shape, not only color | Pass | Pass |
| 1.4.2 Audio Control | N/A | N/A | N/A |
| 1.4.3 Contrast (Minimum) | Pass: 4.5:1 in both themes, colors adjusted where GPUI Kit's fall short | Pass | Pass |
| 1.4.4 Resize Text | Pass: Zoom In to 200 %; layout reflows | Pass: browser zoom to 200 % reflows | Pass |
| 1.4.5 Images of Text | Pass | Pass | Pass |
| 1.4.10 Reflow | Pass at 320 and 640 pixels | Pass at 320 CSS pixels and 200 % | Pass |
| 1.4.11 Non-text Contrast | Pass: input edges and focus ring 3:1 | Pass | Pass |
| 1.4.12 Text Spacing | N/A: no user style sheets in native software | N/A: canvas text has no style properties | Pass |
| 1.4.13 Content on Hover or Focus | NV: GPUI Kit tooltips dismiss on press; a preview of a linked document stays while the pointer is on the link or the preview, and closes on Escape, as a test checks | NV | N/A |
| 2.1.1 Keyboard | Pass: every function, including the sidebar's trees, panes, and sizes (4.1) | Pass for the same interface | Pass |
| 2.1.2 No Keyboard Trap | Pass: Escape leaves the text | Pass | Pass |
| 2.1.4 Character Key Shortcuts | Pass: shortcuts need a modifier | Pass | N/A |
| 2.2.1 Timing Adjustable | NV: notifications hide after a few seconds; they are also announced | NV | Pass |
| 2.2.2 Pause, Stop, Hide | Pass | Pass | Pass |
| 2.3.1 Three Flashes | Pass | Pass | Pass |
| 2.4.1 Bypass Blocks | Pass: search, Go to Document, focus moves between panes | Fail (5) | Pass: `main` landmark |
| 2.4.2 Page Titled | Pass: the window names the open document | Pass: the tab names the open document | Pass: each page names its purpose, such as "Sign in — RefMD" |
| 2.4.3 Focus Order | Pass: focus moves to a control when a screen, step, dialog, or page of a dialog changes, including a new device's request to join and the prompt for it (4.1) | Pass for the same interface | Pass |
| 2.4.4 Link Purpose | Pass | Fail (5) | Pass |
| 2.4.5 Multiple Ways | Pass: tree, search, Go to Document | Pass | N/A |
| 2.4.6 Headings and Labels | Pass | Fail (5) | Pass (6) |
| 2.4.7 Focus Visible | Pass: focus ring in the ring color | Pass (drawn) | Pass: 3-pixel outline |
| 2.4.11 Focus Not Obscured | Pass: dialogs hold focus inside | Pass | Pass |
| 2.5.1 Pointer Gestures | Pass | Pass | Pass |
| 2.5.2 Pointer Cancellation | Pass: actions on release | Pass | Pass |
| 2.5.3 Label in Name | Pass: names are the visible labels | Fail (5) | Pass (6) |
| 2.5.4 Motion Actuation | N/A | N/A | N/A |
| 2.5.7 Dragging Movements | Pass: what dragging tabs and documents does, the tab's and the file tree's menus do (move left or right, split, move to a folder, open in a new tab or to the right), and Widen and Narrow Pane resize | Pass | N/A |
| 2.5.8 Target Size (Minimum) | Pass | Pass | Pass: language links are 24 pixels tall |
| 3.1.1 Language of Page | NV | Pass: `lang` follows the interface's language | Pass: every page, including error pages, states its language |
| 3.1.2 Language of Parts | Pass: language names in their own language are short labels | Pass | Pass |
| 3.2.1 On Focus | Pass | Pass | Pass |
| 3.2.2 On Input | Pass | Pass | Pass |
| 3.2.3 Consistent Navigation | Pass | Pass | Pass |
| 3.2.4 Consistent Identification | Pass | Pass | Pass |
| 3.2.6 Consistent Help | N/A: no help mechanism | N/A | N/A |
| 3.3.1 Error Identification | Pass: errors in text beside the control | Fail (5) | Pass |
| 3.3.2 Labels or Instructions | Pass | Fail (5) | Pass (6) |
| 3.3.3 Error Suggestion | Pass: messages say what to do | Pass | Pass |
| 3.3.4 Error Prevention | Pass: removal and permanent deletion are confirmed | Pass | Pass |
| 3.3.7 Redundant Entry | Pass | Pass | Pass |
| 3.3.8 Accessible Authentication | Pass: sign-in in the browser; emoji are compared by picture and name, keys pasted | Pass | Pass: password managers, pasted codes, passkeys |
| 4.1.2 Name, Role, Value | Pass, read with Orca (4.1) | Fail (5) | Pass (6) |
| 4.1.3 Status Messages | Pass: notifications and status in live regions; Orca announced the connection status and each step of signing in (4.1) | Fail (5) | NV |

## 4. Desktop Client

The desktop client exposes its interface to AT-SPI on Linux, NSAccessibility
on macOS, and UI Automation on Windows through GPUI's AccessKit adapters. The
evaluation found and fixed these failures:

- buttons of 20 pixels, now 24 (2.5.8);
- a layout that left controls outside a narrow window, and no way to enlarge
  text (1.4.10, 1.4.4);
- notifications that assistive technology did not announce, since GPUI Kit's
  toasts are not live regions (4.1.3);
- section titles that were not headings (1.3.1);
- a window title that did not change with the document (2.4.2);
- the sidebar's tree and the pane dividers, which needed a pointer, and the
  text, which kept the keyboard (2.1.1, 2.1.2), fixed before this evaluation;
- colors below the contrast minimums (1.4.3, 1.4.11), also fixed before.

Not verified: the reading of each screen with VoiceOver on macOS and with
NVDA and Narrator on Windows, the language of the interface reported to
assistive technology (3.1.1), and how long notifications stay (2.2.1).

### 4.1 Orca on Linux

The release build ran under Xvfb with the Openbox window manager,
at-spi2-core 2.62, and Orca 51.2, whose speech was taken from its debug
log. An AT-SPI client read the tree that AccessKit exposes, with roles,
names, states, text, caret, and selection, and logged focus, text, caret,
selection, name, and announcement events. Keys were sent to the window,
and each step was compared with what Orca said.

The check ran before the workbench took its present layout. Since then the
workspaces moved from a tree to a menu at the sidebar's foot, a document's
reading view became one button, the settings and a workspace's members,
audit log, trash, and transfers became dialogs of pages, sharing became a
popover under its button, with its links and publishing on two tabs, and
the file tree gained renaming in place. The
automated checks of section 1 cover these; Orca's reading of them is to be
checked again (section 7).

What Orca read:

- Sign-in: each step as it appears, with focus on its main control: "Sign
  in to RefMD. Your notes are encrypted on this device. …", "Server entry
  http://127.0.0.1:4473"; "Continue in your browser. …", "Open the sign-in
  page again button"; "Set up your account. …", "Create account button";
  "Save your recovery key. …", then the recovery key itself with "Recovery
  key"; the check box with its state ("checked"); and the language and
  appearance choices as toggle buttons with their pressed state ("System
  toggle button pressed").
- The workbench: focus on the search field when it opens without a
  document; the window title with the open document ("Plan — RefMD"); the
  sidebar's trees, "Workspaces tree" and the documents, read row by row as
  Up, Down, Home, and End move ("Plan", "Notes"), with Enter opening the
  row; the tabs as page tabs with their selected state; and the view modes
  as toggle buttons ("Source toggle button pressed").
- Dialogs and sheets: "New workspace dialog", then the focused field,
  "Workspace name entry", and afterwards the new workspace in its tree
  ("Team"); a sheet as a dialog with its content ("Notifications dialog No
  unread notifications. …"), and Escape returning focus to the button that
  opened it.
- A new device asking to join: on the existing device, without any action,
  the prompt came to the front and Orca read "A new device wants to join
  your account dialog The new device calls itself “RefMD on Linux”, …",
  then "Full access toggle button pressed". Its emoji are a group named by
  the seven names in order ("Elephant, Trophy, Cake, Moon, Banana, Anchor,
  Hourglass"). Approving closed the prompt and returned focus to the
  workbench. A second request, from a device that asked again after
  another gave up, did not prompt until the first expired; the prompt now
  shows the newest request at once.
- Text: each typed character, the line on Up and Down, the character on
  Left, Right, and Home, "blank" at the end of a line, "entire document
  selected" for Select All, the selected text and "selected" for Shift with
  arrows, and "Text unselected." when the selection ends. Escape leaves
  the text for the title field.
- Live regions: "Synced" when the connection was ready, and "Offline.
  Changes are saved on this device and sent when the connection returns."
  when it was lost, each once.

Fixed after the check: the recovery key was missing from the tree and is
now reached with Tab; the sign-in titles were not headings; the server
field was named by its placeholder; the steps of signing in were neither
announced nor given focus; the sidebar's trees, GPUI Kit's sidebar menus,
had no name and took no keyboard focus, and are now trees of the
client's own; sheets had no role or name and kept focus on themselves,
and their content is now a dialog named by the sheet's title that takes
focus; dialogs with composed titles, the new device prompt among them,
were announced as "dialog" alone and are now named by their titles; focus
fell back to the window after dialogs and when it had nowhere to return,
and now lands on a control; the connection status was read twice, and an
empty status preceded the first notification; buttons that mark a choice
did not report their state; the window title kept a document's old name;
and the theme address field was named by its placeholder.

Fixed after the re-check, and checked by tests rather than again with
Orca: the prompt's emoji, which no key reached and of which only the first
was a node, are a Tab stop that takes focus when the prompt opens, named
by the seven names and described by what to do with them, and each emoji
is named; a new device's screen, on the desktop and the web, has a
level-one heading, moves focus to its main control as its request
progresses (the recovery key while it waits, the emoji, asking again),
and announces its waiting status.

Found and not fixed:

- A form field's label is not passed to its input; the client names each
  input itself. This is GPUI Kit's form field.
- A dialog is named only by a plain-text title. This is GPUI Kit's
  dialog; the client's titles are plain text.
- Ctrl+Right read a space rather than the word reached: word boundaries
  come from AccessKit's text support.

Attached files were not checked with Orca, since the container had no file
chooser to attach one; the tests check that a file's card is a group named
by the file, that its actions name the file ("Save as… notes.txt"), and
that the question before saving it is a dialog named by its title.

Not checked with Orca: notifications as they arrive, the members, share,
history, and plugin panels, the comments in the sidebar (their cards,
the box a comment is written in, and the menu of one's own comment, whose
names and roles the tests check), the suggestions after `[[` and `@`
(chosen with Enter and closed with Escape in the tests), the command palette, the Japanese
interface, braille output, and Orca on Wayland.

## 5. Web Client

In headless Chromium, the client page's accessibility tree has four nodes:
the document, the canvas, a text field, and an unnamed group. The text field
is the hidden field that receives text input and input methods. Buttons,
fields, headings, and every other part of the interface are absent, so a
screen reader cannot perceive or operate the client, though it draws and
responds to the keyboard and pointer like the desktop client.

The cause is in GPUI's web platform (`gpui-fast-web` 0.1.20). GPUI builds the
same AccessKit tree as on the desktop and hands it to the platform window
through `PlatformWindow::a11y_init` and `a11y_tree_update`. The web window
does not implement either, so the tree is dropped. What is missing:

- On `a11y_init`, the window should take the initial tree from the
  activation callback and create a container of DOM elements beside the
  canvas, visually hidden but positioned over it.
- On each `a11y_tree_update`, it should create, change, and remove one
  element per node:
  - the role as an ARIA role or native element (`button`, `checkbox`,
    `textbox`, `tree` and `treeitem`, `tab`, `dialog`, `heading` with
    `aria-level`, `status`);
  - the name as `aria-label`;
  - states as `aria-checked`, `aria-selected`, `aria-expanded`,
    `aria-disabled`, and the value;
  - the node's bounds as the element's position, so that a screen reader's
    focus highlight and touch exploration match what is drawn;
  - AccessKit's `live` property as `aria-live`.
- AccessKit's focus should move DOM focus. A DOM focus change, click, or
  screen reader action should go back to GPUI as an `ActionRequest` (focus,
  click, set value) through the action callback.
- Text fields should share or coordinate with the existing input method
  field, so that text input and input methods keep working.

The application cannot do this from its own code: the tree never leaves the
platform window, which is private to `gpui-fast-web`. The changes belong in
`gpui-fast-web` upstream. Until they are released, RefMD can carry them as a
patch of that crate in its dependency graph.

The rest of the web client follows the desktop client's results, since the
interface is shared. Two failures remain in its own code (section 7).

## 6. Server Pages

The server pages run no scripts. Every field has its own identifier and a
visible label that names it, email fields declare `autocomplete` (`email` or
`username`) and password fields `current-password` or `new-password`, each page
title names the page ("Sign in — RefMD", "Allow access — RefMD"), and every
error status is a complete page with the interface language, a title, and a
link back to sign-in. Language links are 24 pixels tall.

The pages also pass:

- contrast;
- reflow at 320 CSS pixels and at 200 % zoom;
- user text spacing, with nothing clipped;
- a 3-pixel focus outline on every control reached with Tab.

The publication pages were not evaluated.

## 7. Remaining Work

- The web client's DOM mirror of the accessibility tree (section 5).
- The findings of section 4.1 that are not fixed.
- Orca's reading of the workbench in its present layout (section 4.1): the
  tabs and the ribbon, the workspace menu, the file tree's menu and
  renaming, the dialogs of pages, and the share popover.
- Screen reader testing with VoiceOver on macOS and with NVDA and Narrator
  on Windows, and of the web client once its mirror exists.
