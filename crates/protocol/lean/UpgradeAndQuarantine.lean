/- Machine-checked proofs for key chain quarantine and v2 key usability
   (`crates/protocol/src/policy.rs`). -/
import Invariants.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
open refmd_protocol

namespace RefmdInvariants.UpgradeAndQuarantine

/-- Key chain quarantine step: if a node is already poisoned OR its direct
    parent chain fails verification, traversal NEVER continues. -/
theorem poisoned_or_unverified_node_never_continues
    (already_poisoned verified : Bool)
    (hbad : already_poisoned = true ∨ verified = false) :
    policy.evaluate_chain_node already_poisoned verified ≠ ok policy.ChainStepOutcome.Continue := by
  unfold policy.evaluate_chain_node
  cases already_poisoned <;> cases verified <;> simp_all

/-- Atomic all-or-nothing key chain finalization: any poisoned ancestor forces
    `QuarantineAll` (zero partial commits). -/
theorem finalize_key_chain_atomic (any_poisoned : Bool) :
    (any_poisoned = true →
      policy.finalize_key_chain any_poisoned = ok policy.ChainFinalDecision.QuarantineAll) ∧
    (any_poisoned = false →
      policy.finalize_key_chain any_poisoned = ok policy.ChainFinalDecision.CommitAll) := by
  unfold policy.finalize_key_chain
  constructor <;> intro h <;> simp [h]

/-- A poisoned or legacy v1 key is never eligible as an active v2 workspace key. -/
theorem can_use_workspace_key_v2_iff (is_poisoned is_legacy : Bool) :
    policy.can_use_workspace_key_v2 is_poisoned is_legacy =
      ok (!is_poisoned && !is_legacy) := by
  unfold policy.can_use_workspace_key_v2
  cases is_poisoned <;> cases is_legacy <;> rfl

end RefmdInvariants.UpgradeAndQuarantine
