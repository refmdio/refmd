# Contributing to RefMD

Guidelines for repository layout, module boundaries, and testing expectations when opening pull requests.

## 1. Repository & Responsibility Boundaries

- **Core vs. Ecosystem Packages**:
  - Core product code lives in `crates/*` (9 Rust crates: `protocol`, `model`, `markdown`, `git`, `plugins`, `nvim`, `engine`, `cli`, `app`), `lib/*` (`Refmd` domain + `RefmdWeb` transport), `native/*` (Rustler NIFs), and `test/*`.
  - `plugins/` (official Micro-WASI plugins) and `sdk/` (multi-language plugin SDKs) are standalone ecosystem packages. **Never couple core crates or core test suites (`crates/*`, `lib/*`, `test/*`) to files inside `plugins/` or `sdk/`** (except `mix refmd.sdk_parity`, which checks host API parity).
- **Direction of Dependencies**:
  - In Elixir, `Refmd` (domain) must never call `RefmdWeb` (HTTP/WebSocket/views).
  - In Rust, keep pure data/codecs in `refmd-model`, `refmd-markdown`, and `refmd-protocol`; keep runtime/worker symmetry across `refmd-git`, `refmd-plugins`, and `refmd-nvim`.
- **Source of Truth for Specifications**:
  - Treat source code types, constants (`MAX_*`, `*_CAP`, `*_LIMIT`, `*_TTL`), database constraints, and public interfaces—not prose documentation—as the authoritative specification for tests and benchmarks.
- **Elixir-Driven Tooling**:
  - Mix (`mix`) orchestrates builds, server tests, coverage audits, and end-to-end checks. Avoid introducing Node-based test runners or tooling into the core workflow.

## 2. Test Placement & Shared Helpers

Avoid scattering ad-hoc mock implementations or workflow-named grab-bag files.

### Rust (`crates/<crate>/`)
- **Module unit tests**: Use a short inline `#[cfg(test)] mod tests` for small leaf files, or `tests.rs` / `tests/<domain>.rs` inside the module directory. Do not add `*_tests.rs` siblings or method-named files (such as `ep_bva.rs`).
- **Crate integration, property, & benchmark tests**: Place public-seam tests under `crates/<crate>/tests/<domain>.rs`, property/fuzz suites in `tests/fuzz_parsers.rs`, and benchmarks in `tests/perf.rs` (or `tests/perf/<topic>.rs`).
- **Single-source fixtures & fuzz oracles**:
  - Reuse crate-level test adapters (`crates/engine/src/testing.rs`, `crates/app/src/testing.rs`, `crates/cli/src/testing.rs`, `test/perf/support/src/lib.rs`) instead of defining local mock `Backend` / `PluginHost` / `Engine` / `mutate_bytes` copies.
  - Put parser/sanitizer fuzz targets and security oracles in `crates/<crate>/src/fuzz.rs` (`#[cfg(any(test, feature = "fuzzing"))]`) so both `proptest` (`crates/<crate>/tests/fuzz_parsers.rs`) and `libFuzzer` (`test/fuzz/fuzz_targets/*.rs`) execute the exact same oracle.

### Elixir (`test/`)
- **Mirror `lib/`**: Place domain tests under `test/refmd/<context>/<module>_test.exs` and web/transport tests under `test/refmd_web/{controllers,channels,plugs}/<module>_test.exs`. Avoid multi-domain grab-bag files (e.g. `misc_test.exs`, `coverage_closure_test.exs`).
- **Shared fixtures**: Reuse `Refmd.ScenarioFixtures`, `Refmd.AccountsFixtures`, `Refmd.V2Fixtures`, and `Refmd.SqlHelpers` in `test/support/`.

## 3. Test Naming Guidelines

Names do not need rigid ceremony, but a reader seeing a failing test name in CI should immediately understand **what capability broke under what condition**:

- **Name behavior, not numbers or test techniques**:
  - Prefer `svg_sanitizer_enforces_depth_limits_and_blocks_adversarial_bypasses` or `offline_trash_then_purge_delivers_tombstone_after_prior_content_updates` over `integ_01a_...`, `ec2_...`, `bva_...`, or `test_case_3`.
- **Parameterized tables (`#[rstest]` / ExUnit loops)**:
  - Use descriptive `#[case::at_exact_limit(...)]` / `#[case::one_byte_over_limit(...)]` labels in Rust and `describe "function_name/arity"` blocks in Elixir.

## 4. Test Design: Equivalence Partitioning & Boundary Values

Prefer systematic equivalence classes and boundary checks over arbitrary middle-of-the-road sample inputs:

1. **Boundary Value Analysis (BVA)**: Whenever code enforces a size, count, depth, quota, or time window (`limit`), test at least **`limit - 1` (valid), `limit` (exact boundary), and `limit + 1` (rejected/evicted)**, plus `0` / empty input.
2. **Multi-line & Structural Property Inputs**:
   - In `proptest`, remember regex `.` excludes `\n`; use `"(?s).{0,N}"` or explicit LF/CRLF/UTF-8 generators when testing text parsers, and mutate valid headers/archives (`refmd_perf_support::mutate_bytes`) so binary parsers execute past magic-byte checks.
   - When adding a new `ObjectType` or wire enum variant, prefer exhaustive `match` expressions (no `_ =>` wildcard) in seed generators and admission matrices.
3. **Layered Coverage Scrutiny (`mix refmd.coverage`)**:
   - Cryptography, authorization policies, wire codecs, sanitizers, and quotas: aim for **90%+** line coverage with explicit boundary assertions.
   - Sync engine, server domain, federation, Git state machine, and MCP server: aim for **85–90%+**.
   - OS keychains, Erlang node bootstrap, and GUI window glue: test through clean adapter seams or E2E harnesses—never add brittle implementation-coupled mocks just to inflate line percentages.

## 5. Pre-PR Verification

```sh
mix precommit                        # Compile (--warnings-as-errors), format, ExUnit, Rekindle check
mix refmd.coverage                   # Elixir coverage summary (add --rust or --all for LLVM Rust report)
cargo fmt --all -- --check
cargo clippy --workspace --exclude refmd-app --all-targets -- -D warnings
cargo clippy -p refmd-app --features desktop --all-targets -- -D warnings
cargo check --manifest-path test/fuzz/Cargo.toml --bins
```
