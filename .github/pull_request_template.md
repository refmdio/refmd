## Summary

<!-- What changed and why? -->

## Verification & Testing Checklist

- [ ] Tests exercise behavior through public seams and follow domain-mirrored placement (`CONTRIBUTING.md`).
- [ ] New or changed limits, quotas, timeouts, or capacities include boundary cases (`0`/empty, `limit - 1`, `limit`, `limit + 1`).
- [ ] Shared test helpers/mocks/oracles (`testing.rs`, `src/fuzz.rs`, `Refmd.ScenarioFixtures`) are reused without duplicating fixtures.
- [ ] `mix precommit` and `cargo clippy` pass with zero warnings.
