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
  - every control on every screen, sheet, and dialog has a name;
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
- **Manual review** covered the remaining criteria from the code and the
  documents.

Not done: testing with screen readers (VoiceOver, NVDA, Narrator, Orca), on
macOS and Windows, and on touch devices. Results marked *not verified* need
them.

## 2. Summary

| Interface | Result |
| --- | --- |
| Desktop client | Passes the criteria evaluated. Several need verification with screen readers (section 4). |
| Web client | **Does not conform.** The browser receives no accessibility tree: assistive technology finds only a canvas and a text field (section 5). |
| Server pages | **Does not conform.** Unnamed form fields, missing input purposes, page titles, and error pages (section 6). |

Requirement 2.5 is therefore not yet met.

## 3. Results by Success Criterion

Pass, Fail, N/A (not applicable), or NV (not verified).

| Criterion | Desktop | Web client | Server pages |
| --- | --- | --- | --- |
| 1.1.1 Non-text Content | Pass: icon buttons and images have names; plugin images use their `label` | Fail (5) | Pass |
| 1.2.1–1.2.5 Time-based Media | N/A | N/A | N/A |
| 1.3.1 Info and Relationships | Pass: roles of controls, trees, tabs; section headings are headings | Fail (5) | Fail (6.1) |
| 1.3.2 Meaningful Sequence | Pass: reading order follows layout | Fail (5) | Pass |
| 1.3.3 Sensory Characteristics | Pass | Pass | Pass |
| 1.3.4 Orientation | Pass: not locked | Pass | Pass |
| 1.3.5 Identify Input Purpose | N/A: no fields about the user; sign-in is on server pages | N/A | Fail (6.2) |
| 1.4.1 Use of Color | Pass: states have text or shape, not only color | Pass | Pass |
| 1.4.2 Audio Control | N/A | N/A | N/A |
| 1.4.3 Contrast (Minimum) | Pass: 4.5:1 in both themes, colors adjusted where GPUI Kit's fall short | Pass | Pass |
| 1.4.4 Resize Text | Pass: Zoom In to 200 %; layout reflows | Pass: browser zoom to 200 % reflows | Pass |
| 1.4.5 Images of Text | Pass | Pass | Pass |
| 1.4.10 Reflow | Pass at 320 and 640 pixels | Pass at 320 CSS pixels and 200 % | Pass |
| 1.4.11 Non-text Contrast | Pass: input edges and focus ring 3:1 | Pass | Pass |
| 1.4.12 Text Spacing | N/A: no user style sheets in native software | N/A: canvas text has no style properties | Pass |
| 1.4.13 Content on Hover or Focus | NV: GPUI Kit tooltips dismiss on press | NV | N/A |
| 2.1.1 Keyboard | Pass: every function, including tree, panes, and sizes | Pass for the same interface | Pass |
| 2.1.2 No Keyboard Trap | Pass: Escape leaves the text | Pass | Pass |
| 2.1.4 Character Key Shortcuts | Pass: shortcuts need a modifier | Pass | N/A |
| 2.2.1 Timing Adjustable | NV: notifications hide after a few seconds; they are also announced | NV | Pass |
| 2.2.2 Pause, Stop, Hide | Pass | Pass | Pass |
| 2.3.1 Three Flashes | Pass | Pass | Pass |
| 2.4.1 Bypass Blocks | Pass: search, Go to Document, focus moves between panes | Fail (5) | Pass: `main` landmark |
| 2.4.2 Page Titled | Pass: the window names the open document | Pass: the tab names the open document | Fail (6.3) |
| 2.4.3 Focus Order | Pass | Pass for the same interface | Pass |
| 2.4.4 Link Purpose | Pass | Fail (5) | Pass |
| 2.4.5 Multiple Ways | Pass: tree, search, Go to Document | Pass | N/A |
| 2.4.6 Headings and Labels | Pass | Fail (5) | Fail (6.1) |
| 2.4.7 Focus Visible | Pass: focus ring in the ring color | Pass (drawn) | Pass: 3-pixel outline |
| 2.4.11 Focus Not Obscured | Pass: dialogs and sheets hold focus inside | Pass | Pass |
| 2.5.1 Pointer Gestures | Pass | Pass | Pass |
| 2.5.2 Pointer Cancellation | Pass: actions on release | Pass | Pass |
| 2.5.3 Label in Name | Pass: names are the visible labels | Fail (5) | Fail (6.1) |
| 2.5.4 Motion Actuation | N/A | N/A | N/A |
| 2.5.7 Dragging Movements | Pass: Widen and Narrow Pane, Move…, palette | Pass | N/A |
| 2.5.8 Target Size (Minimum) | Pass, except two buttons pending (7) | Fail: language buttons 20 pixels (7) | Pass, by the spacing exception for the language links |
| 3.1.1 Language of Page | NV | Fail: `lang` stays `en` in Japanese (7) | Fail on error pages (6.4) |
| 3.1.2 Language of Parts | Pass: language names in their own language are short labels | Pass | Pass |
| 3.2.1 On Focus | Pass | Pass | Pass |
| 3.2.2 On Input | Pass | Pass | Pass |
| 3.2.3 Consistent Navigation | Pass | Pass | Pass |
| 3.2.4 Consistent Identification | Pass | Pass | Pass |
| 3.2.6 Consistent Help | N/A: no help mechanism | N/A | N/A |
| 3.3.1 Error Identification | Pass: errors in text beside the control | Fail (5) | Pass |
| 3.3.2 Labels or Instructions | Pass | Fail (5) | Fail (6.1) |
| 3.3.3 Error Suggestion | Pass: messages say what to do | Pass | Pass |
| 3.3.4 Error Prevention | Pass: removal and permanent deletion are confirmed | Pass | Pass |
| 3.3.7 Redundant Entry | Pass | Pass | Pass |
| 3.3.8 Accessible Authentication | Pass: sign-in in the browser; codes are compared, keys pasted | Pass | Pass: password managers, pasted codes, passkeys |
| 4.1.2 Name, Role, Value | Pass | Fail (5) | Fail (6.1) |
| 4.1.3 Status Messages | Pass: notifications and status in live regions | Fail (5) | NV |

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

Not verified: the reading of each screen by a screen reader on each
platform, the language of the interface reported to assistive technology
(3.1.1), and how long notifications stay (2.2.1).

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

1. **Unnamed fields (1.3.1, 2.4.6, 2.5.3, 3.3.2, 4.1.2).** On the sign-in
   page, three text fields have no accessible name:
   - the email field of the one-time code form;
   - the email field of the registration form;
   - the password field of the registration form.

   The first email field's name is "Email Email a one-time code Email": the
   labels of other forms are attached to it, as when several fields share the
   identifier `email`.
2. **Input purpose (1.3.5).** Two email fields have no `autocomplete`: the one
   of the one-time code form, and the one on the login code page. The other
   fields have `username`, `current-password`, `new-password`, and
   `one-time-code`.
3. **Page titles (2.4.2).** Every page is titled "RefMD". Each should name its
   purpose, such as "Sign in — RefMD" or "Allow access — RefMD".
4. **Error pages (3.1.1, 2.4.2).** The page for an expired form has no `lang`
   attribute and no specific title. Other errors are answered with a status
   message alone, without a document, language, or title.
5. The language links of the sign-in page are 21 pixels tall. They pass by
   the spacing exception of 2.5.8; 24 pixels would remove the dependence on
   it.

The pages pass:

- contrast;
- reflow at 320 CSS pixels and at 200 % zoom;
- user text spacing, with nothing clipped;
- a 3-pixel focus outline on every control reached with Tab;
- labelled fields on the login code and consent pages.

The publication pages were not evaluated.

## 7. Remaining Work

- The web client's DOM mirror of the accessibility tree (section 5).
- The server pages' failures (section 6).
- The web client's `lang` attribute stays `en` when the interface is in
  Japanese; it should follow the interface's language.
- Buttons still 20 pixels tall:
  - the web client's language and panel buttons;
  - Import and Export in the documents group (listed as pending in the target
    size test).
- Screen reader testing on each desktop platform, and of the web client once
  its mirror exists.
