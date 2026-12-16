/- Machine-checked proofs for one-way v1->v2 upgrade ratchet and key quarantine
   (`crates/protocol/src/policy.rs`). -/
import Invariants.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
open refmd_protocol

namespace RefmdInvariants.UpgradeAndQuarantine

private theorem ok_inj {α : Type _} {a b : α} (h : (ok a : RustM α) = ok b) : a = b := by
  have hs : WP.spec (ok a) (· = a) := (WP.spec_ok a).mpr rfl
  rw [h, WP.spec_ok] at hs
  exact hs.symm

/-- One-way v2 ratchet (downgrade impossibility): once a workspace is in v2 DAG
    mode (`is_v2 = true`), `evaluate_v2_write_mode` NEVER returns `StayLegacyV1`
    and NEVER returns `EligibleToUpgrade`. It strictly returns `UseActiveV2Key`
    when an active v2 key is held, or fails closed with `FailClosedNoV2Key`. -/
theorem v2_workspace_never_downgrades (input : policy.V2WriteModeInput)
    (hv2 : input.is_v2 = true) :
    (input.has_active_v2_key = true →
      policy.evaluate_v2_write_mode input = ok policy.V2WriteMode.UseActiveV2Key) ∧
    (input.has_active_v2_key = false →
      policy.evaluate_v2_write_mode input = ok policy.V2WriteMode.FailClosedNoV2Key) := by
  unfold policy.evaluate_v2_write_mode
  constructor
  · intro hk; simp [hk]
  · intro hk; simp [hk, hv2]

/-- Corollary: `evaluate_v2_write_mode` never returns `StayLegacyV1` on a v2
    workspace. -/
theorem v2_write_mode_not_legacy (input : policy.V2WriteModeInput)
    (hv2 : input.is_v2 = true) :
    policy.evaluate_v2_write_mode input ≠ ok policy.V2WriteMode.StayLegacyV1 := by
  cases hk : input.has_active_v2_key
  · rw [(v2_workspace_never_downgrades input hv2).2 hk]
    intro h; cases ok_inj h
  · rw [(v2_workspace_never_downgrades input hv2).1 hk]
    intro h; cases ok_inj h

/-- A legacy v1 workspace with pending v1 authorization entries in the outbox
    never triggers an upgrade (prevents attaching `ProtocolUpgrade` to a stale
    v1 tip). -/
theorem pending_v1_auth_defers_upgrade (input : policy.V2WriteModeInput)
    (hno_key : input.has_active_v2_key = false)
    (hv1 : input.is_v2 = false)
    (hpending : input.has_pending_v1_auth = true) :
    policy.evaluate_v2_write_mode input ≠ ok policy.V2WriteMode.EligibleToUpgrade := by
  unfold policy.evaluate_v2_write_mode
  cases input with
  | mk hk hv2 hsrv hfull hdel hperm hp =>
    cases hk <;> cases hv2 <;> cases hsrv <;> cases hfull <;> cases hdel <;> cases hperm <;> cases hp
    all_goals simp_all

/-- A deleted legacy workspace without an active v2 key is never upgraded and
    refuses writes when a full device on a v2 server attempts to upgrade it. -/
theorem deleted_workspace_cannot_upgrade (input : policy.V2WriteModeInput)
    (hdel : input.deleted = true) :
    policy.evaluate_v2_write_mode input ≠ ok policy.V2WriteMode.EligibleToUpgrade := by
  unfold policy.evaluate_v2_write_mode
  cases input with
  | mk hk hv2 hsrv hfull hd hperm hp =>
    cases hk <;> cases hv2 <;> cases hsrv <;> cases hfull <;> cases hd <;> cases hperm <;> cases hp
    all_goals simp_all

/-- Exact characterization of automatic v1 -> v2 upgrade eligibility: every
    single safety precondition must hold simultaneously. -/
theorem can_auto_upgrade_workspace_iff (input : policy.AutoUpgradeInput) :
    policy.can_auto_upgrade_workspace input =
      ok (input.server_dag_v2 && input.is_full_device && !input.has_outbox &&
          !input.is_forked && !input.is_v2 && !input.deleted &&
          !input.needs_key_replacement) := by
  unfold policy.can_auto_upgrade_workspace
  cases input with
  | mk s f o fk v2 d nkr =>
    cases s <;> cases f <;> cases o <;> cases fk <;> cases v2 <;> cases d <;> cases nkr <;> rfl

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
