/- Top-level entry point for RefMD protocol Lean 4 proof obligations.
   Every theorem here is machine-checked directly against the definitions
   extracted from `crates/protocol/src/` by `hax` (`charon` + `aeneas`). -/
import Invariants.Verification.WireCodec
import Invariants.Verification.Permissions
import Invariants.Verification.ForkPolicy
import Invariants.Verification.RestrictedScope
import Invariants.Verification.UpgradeAndQuarantine
import Invariants.Verification.StateResolution
import Invariants.Verification.Counters
import Invariants.Verification.QuarantineGraph
import Invariants.Verification.MerkleAndOrdering
import Invariants.Verification.Validators
import Invariants.Verification.RecoveryBits
import Invariants.Verification.PurgeTombstone
