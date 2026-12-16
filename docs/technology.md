# Technology

This document specifies the architecture, the technology stack, and the rules
for selecting and maintaining dependencies. Exact dependency versions are
pinned in the lock files of the repository.

## 1. Architecture

```
                 ┌───────────────────────────────────────────┐
                 │        Rust core (one implementation)      │
                 │  cryptography · canonical encoding ·       │
                 │  verification · synchronization · storage  │
                 └──────┬────────────────┬───────────────┬────┘
                        │                │               │
              native library     WebAssembly         Rustler NIF
                        │                │               │
        ┌───────────────┴──┐   ┌─────────┴────────┐  ┌───┴──────────────┐
        │ Desktop client   │   │ Web client       │  │ Server           │
        │ GPUI + GPUI Kit  │   │ GPUI + GPUI Kit  │  │ Elixir · Phoenix │
        │ Command-line     │   │ in the browser   │  │ Ecto · PostgreSQL│
        └──────────────────┘   └──────────────────┘  └──────────────────┘
```

- One Rust core implements the cryptographic suites, the canonical encoding of
  every signed or encrypted structure, the verification of signatures,
  certificates, and logs, synchronization, and local storage.
- Native clients link the core directly. The web client runs it as
  WebAssembly. The server calls it as a library through a Rustler NIF.
- All server application logic is written in Elixir. The server uses the core
  only to parse and verify the signed structures it stores and relays, and to
  evaluate authorization logs and DAG state, so that servers and clients
  interpret them identically and malformed or unauthorized submissions are
  rejected early. Independent servers can also replicate encrypted workspaces
  directly over ML-DSA-87 signed HTTP without a central relay. No security
  claim depends on these server-side checks, because clients verify everything
  themselves. The server never decrypts protected content.

## 2. Server

| Area | Technology |
| --- | --- |
| Language and runtime | Elixir on Erlang/OTP 29 or later, built with OpenSSL 3.5 or later for ML-DSA |
| Web framework | Phoenix, served by Bandit |
| Data layer | Ecto with PostgreSQL |
| Database | PostgreSQL 19 or later |
| Real-time transport | Phoenix Channels |
| Background jobs | Oban |
| Object storage | S3-compatible storage, or the local file system for single-node deployments |
| Email | Swoosh |
| Password login | Ecto and Argon2id, with signed session tokens stored in PostgreSQL |
| OpenID Connect and GitHub login | Assent (`Assent.Strategy.OIDC` and `Assent.Strategy.Github`) |
| Email and operator one-time login codes | Implemented in the server, stored as HMAC-SHA256 values |
| Passkey login | WebAuthn through Wax |
| Native and command-line client login | OAuth 2.0 authorization code flow with PKCE through the system browser (RFC 8252), provided by Attesto Phoenix, with access tokens signed with ML-DSA-87 |
| Password hashing | Argon2id |
| Rust core binding | Rustler (compiled from source as a NIF) |

Accounts, login, OAuth, access control, storage, real-time relay, background
jobs, and administration are implemented in Elixir contexts using Ecto over
PostgreSQL and the authorization state that the Rust core has evaluated.

NIF calls that can take longer than one millisecond run on dirty schedulers.
A failure inside the core is returned to Elixir as an error and never
terminates the virtual machine.

## 3. Clients

| Area | Technology |
| --- | --- |
| Language | Rust, stable toolchain |
| User interface | GPUI with GPUI Kit 1.0, for desktop and web |
| Collaborative data types | Loro |
| Markdown parsing | Custom block/inline parsers (`refmd-markdown`, `markdown` crate, GPUI Kit `TextViewState`); `comrak` is used only on the server NIF for HTML publication rendering |
| Local storage | SQLite with SQLCipher, on native targets and in the browser (origin private file system, in a dedicated worker) |
| Local full-text search | SQLite FTS5 with the trigram tokenizer |
| Device key storage | Platform credential store on native targets; non-extractable WebCrypto keys in the browser |
| Server connection | Phoenix Channels through Phoenix Channel Runtime |
| Localization | rust-i18n, with plural rules and number formats from ICU4X |
| Plugins | WebAssembly modules, run by Wasmtime on desktop and by the browser's WebAssembly engine in a worker on the web |
| Mermaid rendering | Merman, in an official plugin |
| Mathematics rendering | RaTeX, in an official plugin, with glyphs outlined from the embedded KaTeX fonts |
| Build and packaging | Rekindle, from the Mix project, building GPUI Kit with the stable toolchain |

The local database is encrypted as a whole, including search indexes, with a
key held in the device key storage ([Local Storage](storage.md)). Clients and
the server exchange data as specified in
[Synchronization and Server API](sync.md).

In the web client, the accessibility tree that GPUI builds for platform
accessibility adapters is to be mirrored into hidden DOM elements that carry
ARIA roles, names, and states, with actions that assistive technology performs
on those elements returned to GPUI. GPUI Fast's web platform does not pass the
tree on yet, so the web client is not yet perceivable by screen readers
([Accessibility](accessibility.md), section 5).

On Linux, the desktop client includes GPUI's Wayland and X11 backends. It
connects to Wayland when `WAYLAND_DISPLAY` names a socket that exists, and
otherwise to X11 when `DISPLAY` is set, so that a stale `WAYLAND_DISPLAY`
does not keep it from starting. Input methods reach it through
text-input-v3 on Wayland and XIM on X11. Under a headless Sway compositor,
a window opens on Wayland, and fcitx5 with Mozc composes Japanese in a text
field through text-input-v3 (preedit, then committed text); under Xvfb, a
window opens on X11, and fcitx5 with Mozc composes through XIM, with the
preedit drawn in the field when fcitx5 uses its on-the-spot style.

On iOS and Android, the web client runs as an installed web app. It requests
persistent storage, because browsers may otherwise evict an origin's data,
including device keys and unsent changes. On iOS, persistent storage is granted
to web apps added to the Home Screen.

Documents open in tabs, in panes that split the window side by side or one
above the other; each tab shows its document as Markdown source, in rendered
editing, or as a preview, with an optional WASI-sandboxed Neovim mode. Every
command is listed in a command palette, and its keyboard shortcut can be
changed. The workbench matches shortcuts itself, before GPUI's key bindings, so
a shortcut that is changed or removed stops working at once. The layout of the
panes and tabs and zoom remain device-local settings, while personal
preferences (such as keyboard shortcuts, default open mode, bookmarks,
built-in features, Neovim configuration, appearance, and language) are synchronized
end-to-end encrypted across the account's full devices. The carets and
selections of others who have a document open are drawn in their colors, from
encrypted presence messages ([Synchronization and Server API](sync.md), section
10).

### 3.1 Plugins

A plugin is one WebAssembly module, which runs unchanged on every platform. Its
interface, capabilities, contributions, and limits are specified in
[Plugins](plugins.md).
Each plugin instance has its own memory and reaches the client only through
host functions, and each host function checks the grant of the plugin that
calls it. The checks are implemented once in the client engine, independently
of the WebAssembly engine.

| Resource | Desktop | Web |
| --- | --- | --- |
| CPU time | Fuel or epoch interruption in Wasmtime | Termination of the plugin's worker |
| Memory | Store limits in Wasmtime | An imported memory with a maximum size |

Plugins do not draw. A plugin view is a description that the client renders
with GPUI Kit components, and a renderer returns SVG, which the client draws
without scripts or external references and within size limits. Compiled
plugins are cached on desktop, so that a plugin is compiled once per version.

### 3.2 Languages and Fonts

The interface is in English and Japanese (requirement 2.6). Each language
is one catalog of messages, `crates/app/locales/<tag>.yml`, named by its BCP 47
tag; every catalog has the same stable keys, `%{name}` marks values, and the
key `language.name` is the language's name in itself. A test checks that every
catalog has every key with the same values. GPUI Kit's own components follow
the same language, falling back from a region to its language and then to
English. The language is the operating system's on desktop and the browser's
preferred language on the web, matched to the catalogs by language, script,
and region (`zh-Hant-HK` takes `zh-TW` when there is no `zh-HK`), unless the
user chooses one in Preferences; the choice is cached locally (in the data
directory on desktop and in local storage on the web) for pre-sign-in use and
synchronized end-to-end encrypted across the account's full devices once signed
in. Counts take
the language's CLDR plural forms and numbers its digits and grouping, through
ICU4X; times use the catalog's pattern, `format.datetime`.

Adding a language takes no code:

1. Copy `crates/app/locales/en.yml` to `<tag>.yml` and translate every text,
   keeping the `%{name}` marks; for a count, give the forms of the language's
   CLDR plural categories (`.one`, `.few`, `.many`, …), of which `.other` is
   required.
2. Add the language to the server's pages with a gettext locale,
   `priv/gettext/<locale>/LC_MESSAGES`.
3. If the language's script may lack a font, add a font of it to the web
   client's on-demand fonts (`@fonts` in `mix refmd.web_fonts`) and the
   script's families to the desktop's font check (`SCRIPTS` in
   `crates/app/src/desktop/preferences.rs`).

Right-to-left scripts are not supported yet.

On desktop, GPUI lays out text with the platform's text system, which falls
back glyph by glyph to installed fonts: Core Text on macOS, which has Hiragino
Sans; DirectWrite on Windows, which has Yu Gothic and Meiryo; and cosmic-text
on Linux, over the fonts fontconfig finds. Linux packages depend on a font
that covers Japanese, such as Noto Sans CJK. When the interface is in
Japanese and no installed font covers Japanese, the client says so and names
a font to install.

The web client cannot use installed fonts, and fonts for Japanese and other
large scripts would exceed the initial download (requirement 2.6, and the
limit in requirements section 2.3). They are loaded on demand:

- The initial download carries fonts for Latin text only: a text face in the
  two weights the interface uses and a monospace face.
- Fonts for large scripts, such as Noto Sans JP for Japanese, are split at
  build time into subsets by Unicode range, each of a few tens to a few
  hundred kilobytes, as OpenType files that the server sends compressed. A
  manifest lists each subset's file, its SHA-384 hash, and its
  ranges, and is part of the initial download.
- Before laying out text, the client finds the code points that no loaded
  font covers, fetches the subsets that cover them from the client's own
  origin, checks each against its hash, adds it to GPUI's text system, and
  lays the text out again. Until a subset arrives, the text is drawn with
  missing glyphs. Markdown views, which keep the lines they laid out from
  one frame to the next, are made anew once a font is added, so that their
  text is laid out again too.
- Fetched subsets stay in the browser's cache, keyed by hash, so that the
  next session loads them without the network.
- Where one code point has different shapes by language, as Han characters
  do, the subsets of the interface's language come first.

The fonts are distributed under the SIL Open Font License, whose text ships
with the client.

The Japanese font is Noto Sans JP Regular from Noto CJK release Sans2.004
(the region subset `Sans/SubsetOTF/JP`), under the SIL Open Font License 1.1,
whose text is served beside the subsets as `/fonts/web/OFL.txt`; the bundled
Latin fonts are IBM Plex Sans in regular and semibold weight, for text and
emphasis, and IBM Plex Mono, for code, keys, and codes to compare, under the
same license. `mix refmd.web_fonts`
builds the subsets as part of `mix assets.build` and `mix assets.deploy`
from a table of fonts, one entry per script, each with its family, the
pinned URLs and SHA-256 hashes of the font and its license, the language
whose interface messages it covers, and its groups of code points; adding a
script is adding an entry. The task downloads each font and license and
checks their hashes, and the `web-fonts` program of the `refmd-web-api` crate
subsets the fonts with allsorts, leaving out the code points IBM Plex Sans and
earlier fonts already cover, and gives each subset IBM Plex Sans's line
metrics (its `hhea` ascent, descent, and line gap, and the Windows metrics of
`OS/2`): GPUI places a line's baseline by the largest ascent and descent among
the fonts drawing it, and Noto Sans JP's, taller above the baseline, put a
line with Japanese text about a pixel lower than one without, as in a button. Noto Sans JP is split, the most needed first,
into the characters
of the interface's Japanese messages, which load as soon as the interface is
in Japanese; kana, punctuation, symbols, and full-width forms; the kanji of
JIS X 0208 level 1 and then level 2, as the most frequent; and everything
else, in subsets of 600 code points, about 90 to 300 KB each and 4.7 MB in
all. Each subset is named by the first half of its SHA-384 hash and stored
with a gzip copy in `priv/static/fonts/web/`, which the server
serves at `/fonts/web/<hash>.otf` as immutable. The client's build embeds the
manifest from there, or from `REFMD_WEB_FONTS`; without it the client shows
Latin text only. Han characters take their Japanese shapes, the only ones
the client has.

GPUI draws SVG, such as a plugin's diagram, with a font database of its own,
which on desktop holds the installed fonts. On the web it holds only the
bundled font, so before the client draws a plugin's SVG with text beyond
Latin it loads the subsets that cover the text and turns the text into
outlines with them.

### 3.3 Accessibility

The desktop client addresses requirement 2.5 as follows. The web client's
accessibility mirror is described in section 3; GPUI's web platform does not
provide it yet. [Accessibility Evaluation](accessibility.md) records the
evaluation against WCAG 2.2 of both clients and the server pages.

- **Platform accessibility.** GPUI builds an AccessKit tree of the window,
  which the platform adapters expose: AT-SPI on Linux, NSAccessibility on
  macOS, and UI Automation on Windows. GPUI Kit's components carry roles,
  names, states, and focus into it. A test renders every screen of the
  desktop client, including each dialog, and fails if a control
  that assistive technology reaches has no name.
- **Keyboard.** Every control is reached with Tab and Shift+Tab, and every
  command is in the command palette, with a shortcut the user can change.
  The file tree moves with the arrow keys, Home, and End, opens a row with
  Enter, and opens its menu, with renaming and moving, with Shift+F10; Go
  to Document and Switch Workspace also choose documents, folders, and
  workspaces by typing part of their names; Widen Pane and Narrow Pane resize the panes that dividers
  resize by dragging; Next Tab, Previous Tab, Focus Next Pane, and Focus
  Previous Pane move between tabs and panes. In a document's text, where Tab
  indents, Escape moves focus to the controls before it, so the text is not
  a keyboard trap. When the command palette or a picker closes, focus
  returns to where it was, or moves to what the command opened. A test
  performs these with the keyboard alone.
- **Contrast.** The client adjusts GPUI Kit's theme colors that fall short of
  WCAG 2.2 AA, in the light and dark themes and whenever the theme changes:
  text and its background reach 4.5:1, and the edges of inputs and the focus
  ring reach 3:1 against the background. A test checks these pairs in both
  themes, including muted text on the sidebar, the status bar, and selected
  rows, and the text of primary, danger, and secondary buttons.
- **Limits.** The checks are automated against GPUI Kit's observed elements
  and theme colors; they do not replace testing with screen readers on each
  platform (section 6.1). Images that plugins render carry the names their
  plugins give them.

## 4. Rust Core

| Area | Technology |
| --- | --- |
| HPKE with ML-KEM-1024 | hpke |
| ML-DSA-87 | ml-dsa |
| AES-256-GCM | aes-gcm |
| SHA-384, HKDF, HMAC | sha2, hkdf, hmac |
| Randomness | getrandom |
| Secret handling | zeroize |

The core exposes each cryptographic suite through an interface keyed by its
suite identifier. No other code depends on a cryptographic library directly.

Each document is one Loro document. Every update batch is checked, before it
is imported, to contain only operations of the CRDT peer identifier bound to
the certificate that signed it. Collaborative data types are likewise accessed
only through an interface owned by the core.

## 5. Dependency Policy

- **Licenses.** Dependencies use licenses compatible with distribution under
  MIT or Apache-2.0, such as MIT, Apache-2.0, BSD, ISC, Zlib, and Unicode.
  Any other license requires review before adoption.
- **Pinning.** Every dependency is pinned to an exact version in `Cargo.lock`
  and `mix.lock`, and both files are committed. Upgrades are explicit changes.
- **Advisories.** Continuous integration checks dependencies against the
  RustSec advisory database and the Hex advisory database, and checks licenses.
- **Unsafe code.** RefMD's own Rust code forbids `unsafe`, except in modules
  that bind platform interfaces, which document why it is required. The plugin
  SDK is such a module: the exports of a plugin exchange raw memory addresses
  with the client, and only those exports and the host call use `unsafe`.
- **Toolchain.** Rust is pinned to a stable release, and product builds never
  use a nightly toolchain. Verification tools that require their own pinned
  nightly toolchain run only in verification jobs.
- **Replaceability.** Cryptographic and collaborative data type libraries are
  reachable only through the core's interfaces, so that a library can be
  replaced without changing protocol data.

## 6. Verification

### 6.1 Testing

- The test vectors listed in [Cryptographic Algorithms](crypto/algorithms.md)
  run on native and WebAssembly targets.
- Differential tests compare ML-KEM-1024 and ML-DSA-87 results of the core with
  an independent implementation, including OpenSSL through Erlang/OTP.
- Property-based tests cover the core. Parsers of signed and encrypted
  structures, and the import of collaborative updates, are fuzzed.
- The server is tested with ExUnit and property-based tests, including the
  behavior of the NIF boundary.
- User interface behavior is tested with GPUI Kit's headless UI testing, and
  accessibility is verified on each platform with its assistive technology.

### 6.2 Protocol Verification

The protocols of the [key hierarchy](crypto/key-hierarchy.md) are implemented
in the Rust core as functions for the steps of each party. hax translates these
functions into ProVerif models, and ProVerif checks the claims of the
[threat model](security/threat-model.md) against an attacker that controls the
network and the server. The analyses are in `crates/protocol/proverif`, next to
the code they are extracted from, and `crates/protocol/tests/proverif.rs`
extracts the models with hax and runs every analysis:

```
cargo test -p refmd-protocol --test proverif -- --ignored
```

The test finds `cargo-hax` and `proverif` on the path, or through the
`REFMD_HAX` and `REFMD_PROVERIF` environment variables, and is ignored by
default because it needs both tools.

The cryptographic layer is not translated. The suites, the wire operations
(*Hash*, *Derive*, *Sign*, *Verify*, *Seal*, *Encrypt*), and the labels carry
abstract models as attributes in the source, compiled only when hax translates
the crate. They express HPKE, ML-DSA-87, AES-256-GCM, and HKDF with the ideal
primitives of hax's ProVerif library, and represent the encoding of a structure
by the structure itself, which relies on canonical decoding and on each label
being used with one structure type. The Merkle tree of a resource key batch is
modelled as a collision-resistant hash of its item list with ideal inclusion
proofs. The protocol steps that call them are translated from their code, and
loops over items are unrolled for batches of up to three items.

| Protocol | Analysis | Claims |
| --- | --- | --- |
| Delivering workspace keys and replacing them after a member is removed | `workspace_keys.pv` | An accepted key is the key recorded for its epoch, whoever signed the delivery; deliveries are authenticated; a removed member does not obtain the key of a later epoch |
| Adding a device and transferring account secrets | `enrollment.pv` | A full device certifies only the keys of a new device that asked to join and whose emoji the user compared, although the attacker holds the user's sign-in and makes its own requests and reveals; one request is certified by at most one full device; a full device shows a request for a genuine device's keys only after that device revealed its nonce for it; the new device accepts only the secrets a full device sent; the secrets stay secret. `enrollment_checks.pv` models emoji that can be hit by choosing the last input or searching offline, and finds the attacks without the commitment, with an account nonce that anyone can compute, and without the signature on the reveal |
| Signing and verifying update batches and snapshots | `content.pv` | Content accepted as written by a device was sealed by that device with the same header, even against members; content stays secret from non-members |
| Wrapping resource keys in signed batches | `resource_keys.pv` | A key a member accepts for an epoch was committed by a signer valid in that epoch; an item a guest verifies through its inclusion proof carries the key check of a committed key; a removed member obtains neither the keys of later versions nor the workspace key they are wrapped under |
| Share links and guests | `guests.pv` | Whoever signed link keys or a delivery, including a former member that holds a leaked link, a guest accepts only keys committed for their resource version; guest certificates of a link whose secret has not leaked come only from its guests; the keys of such a link and those delivered to its guests stay secret |
| Revoking a device and replacing keys | `revocation.pv` | The remaining device accepts only the account secrets the revoking client sent, although the revoked device can seal secrets to it; a key accepted for the next epoch is the key recorded for it, although the revoked device's signatures verify; the revoked device obtains neither the new account secrets nor the key of the next epoch |
| Recovery with the recovery key | `recovery.pv` | A new device accepts only the backup a device of the account sealed, although backups are not signed; the recovery key and the seeds in the backup stay secret |
| Requests for operations the server enforces | `server_requests.pv` | The server performs only requests signed by a device that is valid in the latest state of its account log and holds the permission, although the attacker holds the user's login, a revoked device, and a device outside its scope; each request is performed at most once however often it is replayed, because the server records requests by their content rather than their signature |
| Renewing a guest's registration | `guest_renewals.pv` | The server renews a guest's registration only on a renewal signed with the key of its certificate, although the attacker holds the link's access token, the certificate, and every guest token the guest was given; each renewal is honoured at most once |

Each analysis also states reachability queries that must be refuted, so that a
model in which the honest parties cannot complete fails the check, and files
named `*_checks.pv` repeat analyses without a protocol check to confirm that
ProVerif finds the attack the check prevents. Continuous integration translates
the code and runs every analysis on each change. A translation that hax reports
as incomplete, or any verdict other than the expected one, fails the check.

The evaluation of full account and authorization log replay is covered by the
tests of section 6.1, while the underlying security-invariant decision logic
(wire codec boundaries, permission bitmask algebra, fork/rollback detection,
restricted device scope boundaries, one-way v1-to-v2 upgrade ratchet, key-chain
quarantine, and DAG state-resolution RBAC/LWW/C5 rules) is verified separately
in Lean 4 through hax's Charon + Aeneas backend (`[scenario.invariants]` in
`crates/protocol/hax.toml`). The handwritten proofs live in
`crates/protocol/lean/` and are checked against freshly extracted Rust
definitions by `crates/protocol/tests/lean.rs`:

```
cargo test -p refmd-protocol --test lean -- --ignored
```

| Module | Proof file | Machine-checked invariants |
| --- | --- | --- |
| Wire codec primitives (`wire/codec.rs`) | `WireCodec.lean` | `prefix_size` totality, exact TLS 1.3 boundaries, and monotonicity; `Reader::finish` rejects any trailing bytes; `Reader::take` never panics on truncated inputs and preserves exact slice lengths; `Writer::u8` / `Reader::u8` / `Reader::finish` canonical round-trip |
| Permission bitmasks (`authorization/permission.rs`) | `Permissions.lean` | `Permissions::from_bits` rejects reserved bit 15 and round-trips canonical 15-bit masks; `includes` forms a partial order; `intersection` bounds restricted device effective permissions by both role and scope; `union` satisfies the RBAC non-escalation equivalence |
| Fork and rollback policy (`policy.rs`, called by `refmd-engine`) | `ForkPolicy.lean` | `classify_auth_entry_fork` is overflow-free up to `u64::MAX`, ignores idempotent accepted replays, and flags conflicting past entries and divergent immediate successors; `should_refuse_forked` and `should_hold_outbox` fail closed whenever the device's own account or target scope is forked |
| Restricted device scope (`policy.rs`, called by `refmd-engine`) | `RestrictedScope.lean` | Loop termination and exact byte-wise soundness of `id_eq` and `workspace_in_scope`; empty-scope restricted devices operate in no workspace; scoped key delivery requires a full device, non-forked account and workspace, and `Automation` permission; first enrollment refuses certification without verified emoji comparison |
| Upgrade ratchet and key quarantine (`policy.rs`, called by `refmd-engine`) | `UpgradeAndQuarantine.lean` | `evaluate_v2_write_mode` never downgrades a v2 workspace to legacy v1 writes (strictly uses an active v2 key or fails closed); `can_auto_upgrade_workspace` enforces every safety precondition; `evaluate_chain_node` and `finalize_key_chain` guarantee atomic all-or-nothing quarantine on any poisoned ancestor |
| DAG state resolution and RBAC (`policy.rs`, called by `federation/state_res.rs`) | `StateResolution.lean` | `PowerTier` hierarchy and transitivity; LWW slot protection blocks concurrent lower-tier overwrites while permitting causal descendants; RBAC prevents non-owners from assigning the owner role, prevents privilege escalation in role changes, preserves the last workspace owner, and enforces the single-dominating-key C5 predicate |
| AES-GCM sender counters (`policy.rs`, called by `wire/ops.rs` and `refmd-engine`) | `Counters.lean` | `reserve_counter_batch` is total and overflow-free across all `(current, count)`; rejects zero and `> 2^31 - 1` batches; stays on the current generation within the limit; advances `generation + 1` on rollover; and rejects `generation == u32::MAX` instead of wrapping to 0 |
| Directed key-chain taint propagation (`policy.rs`, called by `refmd-engine`) | `QuarantineGraph.lean` | `propagate_taint_pass` and `compute_tainted_nodes` terminate without panic, monotonically quarantine every locally invalid node and its descendants, reach an edge fixed point, and never taint any node in a parent-closed clean set (no sibling-branch over-quarantine on poisoned merge keys) |
| Merkle split, hash ordering, and snapshot dominance (`policy.rs`, called by `keys/merkle.rs` and `federation/`) | `MerkleAndOrdering.lean` | `merkle_split` is total up to `usize::MAX` and returns the unique largest power of two strictly smaller than `size`; `hash_lt` and `is_strictly_sorted_hashes` match exact lexicographic byte ordering and irreflexivity; `snapshot_lex_dominates` forms a strict partial order (irreflexive, asymmetric, transitive, Condorcet-free) over arbitrary preorders |
| Loopback and handle validators (`policy.rs`, called by `keys/link.rs` and `federation/mod.rs`) | `Validators.lean` | `is_loopback_host_bytes` rejects userinfo (`@`), path/query/fragment separators, whitespace/control bytes, and non-`:` suffixes after `[::1]`; `is_valid_ipv4_octet` enforces 1–3 ASCII digits; `is_valid_handle_localpart_syntax` enforces length `3..=32` and rejects consecutive `".."` |
| Recovery key bit packing (`policy.rs`, called by `account/recovery.rs`) | `RecoveryBits.lean` | `pack_recovery_five_bits` never panics for `index < 56` and always returns a 5-bit Base32 index `< 32`; `unpack_recovery_280` is total, rejects any symbol `>= 32`, and enforces zero 4-bit padding (`bits[32] >>> 4 == 0`) on every accepted backup key |

The Lean 4 test rejects any proof file containing `sorry`, `admit`, custom
`axiom`, or `implemented_by` declarations, and continuous integration runs both
the ProVerif and Lean 4 verification suites on every change.

The ProVerif models assume ideal cryptography and represent verified log
results as tables written only by honest parties. The server's record of
performed requests is unique, as the database ensures, and time is abstract:
records outlive the window in which a request's creation time is accepted.
Opening a guest key delivery and checking each of its keys against its resource
key item are translated separately, and the loop that combines them is covered
by tests. Neither ProVerif nor Lean 4 covers cryptographic primitive
implementations, side channels, SQLite/HTTP I/O, or user interfaces, which rely
on the testing in section 6.1. In `enrollment.pv` the seven emoji are modelled
as free of collisions, and `enrollment_checks.pv` shows symbolically why the
commitment and the secrecy of the account's nonce keep them from being chosen;
the chance of 2<sup>-42</sup> per request is not quantified. That one request
is certified once rests on the client rule that a full device certifies a
device only if the account log has no certificate for it, and on the log's
linear order, which the analysis states as a restriction.

### 6.3 Independent Review

An independent security audit of the protocols and their implementation is
completed before RefMD makes public security claims.

## 7. Pending Evaluations

| Topic | Finding and options |
| --- | --- |
| Web graphics backend | In headless Chromium 155 with SwiftShader, GPUI Fast web applications (gpui-fast-web 0.1.22) lose their WebGPU device right after creating it, with the message "A valid external Instance reference no longer exists", and stop rendering. Without WebGPU they render with WebGL2. It is not yet known whether browsers with hardware WebGPU are affected. Options: keep the automatic choice, prefer WebGL2 until the cause is fixed, or recreate the graphics context when the device is lost. |

## 8. Rationale

**No group messaging protocol.** A protocol such as MLS (RFC 9420) would replace
the parts of the design that keep the membership list consistent and deliver
workspace keys. Those parts are a signed log and one encapsulation per member,
and are verified as described in section 6.2. Using MLS would add a new design
that connects MLS groups to devices, resource keys, and authorization logs, and
would require every device to process group changes in order, with separate
groups for each sharing scope. The amount of RefMD-specific design would not
decrease, while its complexity would.

**WebAssembly for plugins.** A JavaScript runtime embedded in the client, such
as GPUI Kit's shell, does not isolate plugins from each other or from the
application: its separate runtimes share one process with the host, and its
design states that untrusted code needs a process boundary. WebAssembly isolates
each instance by construction and runs in every client.

**A WebAssembly engine per platform.** One interpreter on every platform would
run plugins inside the web client's own WebAssembly. Rendering a 1 MiB Markdown
document with the same plugin took about 2.3 seconds that way, against about
45 milliseconds in the browser's WebAssembly engine and 29 milliseconds in
Wasmtime.

**Mobile through the web client.** GPUI Kit provides no mobile platform for
GPUI Fast, and the available mobile platforms for GPUI do not yet support input
method composition or accessibility, which the requirements need on every
platform. In Chrome on Android, the web client renders and accepts touch and
Japanese input method composition; screen reader exposure (TalkBack) depends on
the pending DOM accessibility mirror in `gpui-fast-web`
([Accessibility](accessibility.md), section 5).
Native mobile clients will be reconsidered when a GPUI mobile platform supports
these.

**RaTeX for mathematics.** Renderers return SVG, which every client draws.
RaTeX lays out formulas with KaTeX's rules and fonts and produces SVG; katex-rs
produces HTML and MathML, which the clients do not render. Glyphs are outlined
from the KaTeX fonts embedded in the plugin, so the images need no fonts on the
device.

**Rendered editing block by block.** In rendered editing the document is
drawn as its blocks: headings, paragraphs, lists, block quotes, tables, fenced
code, and thematic breaks. The block under the caret is an ordinary GPUI Kit
text field holding that block's Markdown, and every other block is drawn with
GPUI Kit's Markdown view, or by the renderer plugins for diagrams and formulas.
The text stays Markdown, so the source, rendered editing, and the preview always
agree, and every edit is an edit of the collaborative text. The text field keeps
input method composition, selection, undo, accessibility, and keyboard behavior
identical to the source editor. A single editor that draws rendered Markdown
and edits it in place would have to reimplement caret movement, hit testing,
selection, and input method support over rendered text, which GPUI Kit's text
fields provide only for text laid out as text; styling the Markdown in one text
field with decorations cannot change sizes or hide the markup. Selection does
not extend across blocks; the source mode covers edits that need it.

**SVG for rich plugin output.** Plugins that produce rich pages, such as
slides, return them as SVG images, which the client sanitizes and draws like
renderer output. An embedded web view would run plugin-supplied HTML and
scripts outside the plugin's WebAssembly confinement, would need a different
mechanism in the web client, and would not follow the client's accessibility
tree; SVG has none of these problems and is drawn on every platform.


## 9. Measurements

This section records measurements of the scale and performance targets of the
[requirements](requirements.md), sections 2.2 and 2.3, and what limits the
targets that are not yet met.

### 9.1 Method

The client measurements are tests of the engine, built in release mode and run
with `cargo test -p refmd-engine --features test-support --release --test perf
-- --ignored --nocapture --test-threads 1` (`crates/engine/tests/perf.rs`).
Documents are generated Markdown with headings, lists, code blocks, and some
Japanese text, 1 to 6 KiB each (3.7 KiB on average), in folders two levels
deep; larger documents are built by 10 to 2,000 successive edits, so that their
collaborative state carries a history. Stores are SQLCipher databases on disk
or in memory.

Measurements through a server use a development server with its own database
on the same machine (`test/perf/env.exs`), so the network round-trip time is
close to zero; users are created with `test/perf/tokens.exs`, and
`test/perf/stats.exs` samples the server's schedulers, memory, and processes
during a burst. Measurements without a server use the engine's in-memory
server, which evaluates submissions with the same core.

The machine has an AMD Ryzen AI Max+ 395 (16 cores, 32 threads) and 128 GB of
memory, running Linux. It ran unrelated workloads at the same time, with load
averages between 16 and 80, so the results are upper bounds for an idle
current laptop.

### 9.2 Results

| Target | Requirement | Measured | Met |
| --- | --- | --- | --- |
| Search across 10,000 documents | 200 ms | 31 ms at the 95th percentile for words in every document, 36 ms for a phrase in 1% of documents, 27 ms for a word in one document, 25 ms for Japanese text, and 49 ms for two characters, which match titles; at most 12 ms of it in the trigram index, the rest in listing the visible documents | Yes |
| Opening a cached document of 100 KiB | 500 ms | 1.6 ms (median), 2.1 ms (95th percentile) | Yes |
| Opening a document of 100 KiB that is not cached | 2 s | 0.17 s through a server for a document of 400 update batches, and 0.15 s when the client requests it before its catch-up reaches it; without a server, 0.07 s for 40 batches, 0.19 s for 400, and 0.49 s for 2,000 | Yes |
| An edit visible to another editor | 250 ms at the 95th percentile, round-trip time up to 100 ms | 28 ms at the 95th percentile (20 ms median) with a round-trip time near zero, so about 128 ms with 100 ms | Yes |
| Replacing all keys of a workspace with 10,000 resources | 2 s | 0.27–0.38 s to build and sign the replacement, 0.08 s for the server to evaluate, store, and reply, and 0.43 s for a member's device to verify the replacement and unwrap its keys | Yes |
| 50 members, 10 editing one document at once | Section 2.2 | Server: at most 1.1% of 32 schedulers and 250 MiB of memory while 10 editors made 1,000 changes in 20 s and 49 members received them, with no message queue longer than 9; each scope process used at most 1.5 MiB and each channel process 0.3 MiB. Devices: a member watching the document took in each change 138 ms (median) and 407 ms (95th percentile) after it was made, and kept up until the end | Yes |
| Initial download of the web client | 10 MiB compressed | 7.0 MiB with gzip as the deployment serves it, 4.8 MiB with Brotli, 20.0 MiB uncompressed (main module 15.1 MiB, storage worker 4.6 MiB) | Yes |

Other measurements in the same runs, for a workspace of 10,000 resources:
taking in one remote change takes 6–7 ms (median) for documents of 10 and
100 KiB; creating a document with its text takes 16 ms (median) and one
keystroke in a document of 100 KiB 7 ms, neither growing with the workspace;
listing the documents of the workspace takes 23–28 ms; starting the engine
takes 1.0 s, about 0.1 ms per resource; and a new member's first catch-up of
the workspace takes 18.5 s. Indexing 10,000 documents created in bulk
takes about 15 s of a client's idle time; meanwhile searches answer at once
from what is indexed, and the search view says how many documents remain.

### 9.3 What these results rest on

- **Changes are stored incrementally.** A change appends the operations it
  added to the stored state of its document, and the state is written again
  as one snapshot only after 128 changes or 256 KiB. A document's metadata is
  stored apart from its state and written only when it changes.
- **Search entries are updated lazily.** Saving a document only marks it; the
  client indexes marked documents in the background when idle, and a search
  indexes a few itself before it answers. A document's entry is found by its
  row identifier.
- **Received objects are stored together.** The objects of one batch from the
  server are stored in one transaction, and a document that several of its
  changes touch is loaded and stored once. An object's encoding is the last
  column of its row, so reading the columns that describe objects never reads
  the encodings, and the queries over objects use indexes on resource, on
  objects that wait, and on objects whose content waits for a key.
- **Clients write and use snapshots.** An editor's client writes a snapshot of
  a document after 100 to 149 update batches or 256 KiB of them
  ([Synchronization](sync.md), section 8.2). A client that does not hold a
  document starts it from a snapshot and imports only the changes the
  snapshot does not cover, and opens a document before its catch-up reaches it
  by requesting the document's objects.
- **Work is not repeated.** Only objects that could not be read for lack of a
  key are read again when a key arrives; objects that wait for account
  records or earlier entries are evaluated again only after those grew; and a
  signature is verified once, when its structure is accepted. At start, the
  client rebuilds its verified state from the records and objects it accepted
  without verifying their signatures again, since its database authenticates
  what it holds.
