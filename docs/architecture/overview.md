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
| Language and runtime | Elixir (`~> 1.17`; CI/Nix pinned to 1.20) on Erlang/OTP 29 or later, built with OpenSSL 3.5 or later for ML-DSA |
| Web framework | Phoenix, served by Bandit |
| Data layer | Ecto with PostgreSQL |
| Database | PostgreSQL 19 or later |
| Real-time transport | Phoenix Channels |
| Background jobs | Oban |
| Object storage | S3-compatible storage, or the local file system for single-node deployments |
| Email | Swoosh |
| Password login | Ecto and Argon2id, with signed session tokens stored in PostgreSQL and progressive W3C DBSC session binding |
| OpenID Connect and GitHub login | Assent (`Assent.Strategy.OIDC` including multi-provider slugs, and `Assent.Strategy.Github`) |
| Email and operator one-time login codes | Implemented in the server, stored as HMAC-SHA256 values |
| Passkey login | WebAuthn through Wax |
| Native and command-line client login | OAuth 2.0 authorization code flow with PKCE (RFC 8252), PAR (RFC 9126), and DPoP-bound ML-DSA-87 access tokens (RFC 9449), provided by Attesto Phoenix |
| Rate limiting | Hammer (`ets` per-node default, optional PostgreSQL backend) |
| Federation & relays | S2S ML-DSA-87 HTTP federation (`/_refmd/federation/v1/*`), zero-knowledge Git WebSocket/TCP relay, and optional Web Push subscription registration |
| Rust bindings | Rustler (two NIFs compiled from source: `native/refmd_nif` for protocol/crypto verification, and `native/refmd_renderer` for `comrak` HTML publishing and `usvg`/`resvg` Open Graph PNG rasterization) |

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
| Markdown parsing | Custom block/inline parsers (`refmd-markdown`, `markdown` crate, GPUI Kit `TextViewState`); `comrak` is used only in `native/refmd_renderer` for HTML publication rendering |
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
key held in the device key storage ([Local Storage](local-storage.md)). Clients and
the server exchange data as specified in
[Synchronization and Server API](sync-protocol.md).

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

On iOS and Android, the web client runs as an installable PWA
(`priv/static/manifest.webmanifest` and `priv/static/sw.js`). Its service
worker caches client assets and deep-link shells for offline startup, handles
Web Share Target (`POST /_share-target` → `/#refmd_share=...` fragment, keeping
shared plaintext off the server), and displays Web Push notifications. The web
client uses four dedicated workers (`store`, `plugin`, `nvim`, and `git`) and
requests persistent storage so browsers do not evict device keys or unsent
changes ([Local Storage](local-storage.md), section 3).

Documents open in tabs, in panes that split the window side by side or one
above the other; each tab shows its document as Markdown source, in rendered
editing, or as a preview, with an optional WASI-sandboxed Neovim mode. Every
command is listed in a command palette, and its keyboard shortcut can be
changed. The workbench matches shortcuts itself, before GPUI's key bindings, so
a shortcut that is changed or removed stops working at once. Pane/tab layout
and zoom remain device-local, while personal preferences (`bookmarks`,
`open_mode`, `keymap`, `features`, `nvim_*`, `appearance` including per-theme
settings, `theme_package` up to 2 MiB, `git_credentials`, and `language`)
synchronize end-to-end encrypted across the account's full devices. The carets
and selections of others who have a document open are drawn in their colors,
from encrypted presence messages ([Synchronization and Server API](sync-protocol.md),
section 10).

### 3.1 Plugins

A plugin is one WebAssembly module, which runs unchanged on every platform. Its
interface, capabilities, contributions, and limits are specified in
[Plugins](../developers/plugin-api.md).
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

The bundled fonts are IBM Plex Sans (Regular/SemiBold), IBM Plex Mono, and
Noto Sans JP Regular (SIL Open Font License 1.1; `/fonts/web/OFL.txt`).
`mix refmd.web_fonts` downloads pinned fonts, verifies their SHA-256 hashes,
and runs the `web-fonts` binary (`refmd-model` crate, `--features web-fonts`) with `allsorts` to
emit SHA-384-named immutable `.otf` subsets (with aligned IBM Plex Sans line
metrics) into `priv/static/fonts/web/` for on-demand loading.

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
| V2 workspace key DAG under partitions | `workspace_keys_v2_partition.pv` | Concurrent V2 key replacements across partitioned servers authenticate deliveries, preserve confidentiality against removed members, and reject forged chains |
| V2 resource key wrapping & chaining | `resource_keys_v2.pv` | V2 resource keys wrapped under `refmd.v2.resource-key-chain` and `LinkKeyWrapContextV2` bind resource/link context and exclude removed members |
| V1-to-V2 workspace upgrade migration | `migration_v1_v2.pv` | Upgrading a legacy V1 workspace to V2 cannot be downgraded back to V1 and preserves member/key confidentiality |
| Server-to-server HTTP authentication | `s2s_auth.pv` | ML-DSA-87 `Refmd-S2S` requests bind method, path, body hash, origin, destination, and nonce against replay and cross-server substitution |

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

## 7. Rationale

**No group messaging protocol.** A protocol such as MLS (RFC 9420) would replace
the parts of the design that keep the membership list consistent and deliver
workspace keys. Those parts are a signed DAG and one encapsulation per member,
and are verified as described in section 6.2. Using MLS would add a new design
that connects MLS groups to devices, resource keys, and authorization logs, and
would require every device to process group changes in order, with separate
groups for each sharing scope. The amount of RefMD-specific design would not
decrease, while its complexity would increase.

**WebAssembly for plugins.** A JavaScript runtime embedded in the client does
not isolate plugins from each other or from the application. WebAssembly
isolates each instance by construction and runs in every client.

**A WebAssembly engine per platform.** Native Wasmtime on desktop and the
browser's WebAssembly engine in a worker on the web avoid running a second
interpreter inside the web client's own WebAssembly (about 29–45 ms vs. 2.3 s
for a 1 MiB document).

**Mobile through the web client.** GPUI mobile platforms do not yet provide
full IME composition and accessibility. The web client provides touch and IME
composition on mobile browsers, with screen-reader exposure pending the DOM
accessibility mirror in `gpui-fast-web` (currently 0.1.23;
[Accessibility](accessibility.md), section 5).

**RaTeX for mathematics.** RaTeX outputs self-contained SVG with outlined KaTeX
glyphs, requiring no host math layout engine or device fonts.

**Rendered editing block by block.** In rendered editing the document is drawn
with line-native GPUI elements, interactive front-matter property widgets,
cell-by-cell GFM table editors, and plugin renderers for diagrams and formulas;
the focused block uses a GPUI Kit text field holding its Markdown (with
document-wide cross-block selection, inline Find & Replace, and optional WASI
Neovim visual selection). Keeping the canonical state as Markdown ensures
source, rendered editing, and preview always agree and merge cleanly in Loro.

**SVG for rich plugin output.** Returning sanitized SVG images keeps plugin
rendering inside WebAssembly confinement on both desktop and web without
embedding a web view.

## 8. Performance Architecture and Benchmarks

The engine benchmark suite (`crates/engine/tests/perf/main.rs`) and server load
harness (`test/perf/`) verify the scale and latency targets of
[Requirements](requirements.md), sections 2.2 and 2.3 (e.g., 10,000-document
workspaces, sub-50 ms trigram search, sub-10 ms cached document open, and
50-member concurrent editing). Key mechanisms—incremental document compaction,
lazy FTS5 indexing, batched object transactions, and snapshot-based catch-up—are
detailed in [Local Storage](local-storage.md), section 5, and
[Synchronization](sync-protocol.md), section 8.2.

*Known web graphics caveat:* in headless Chromium with SwiftShader,
`gpui-fast-web` 0.1.23 may lose its WebGPU device immediately after creation;
WebGL2 serves as fallback.
