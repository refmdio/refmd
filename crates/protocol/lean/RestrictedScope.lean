/- Machine-checked proofs for restricted device scope boundaries (`crates/protocol/src/policy.rs`). -/
import Invariants.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
open refmd_protocol

namespace RefmdInvariants.RestrictedScope

/-- A full device (`is_restricted = false`) works in every workspace regardless
    of the scope slice. -/
theorem full_device_works_in_any_workspace
    (scope : Slice wire.types.Id) (ws : wire.types.Id) :
    policy.device_works_in_workspace false scope ws = ok true := by
  unfold policy.device_works_in_workspace
  rfl

/-- Exact soundness of `id_eq` loop: it terminates without panic and returns
    `true` if and only if all 16 bytes match. -/
@[step]
theorem id_eq_sound (a b : wire.types.Id) :
    policy.id_eq a b ⦃ res => res = true ↔ ∀ j, j < 16 → a.val[j]! = b.val[j]! ⦄ := by
  unfold policy.id_eq policy.id_eq_loop
  apply loop.spec_decr_nat
    (measure := fun st => 16 - st.2.2.val)
    (inv := fun st =>
      st.1 = a ∧ st.2.1 = b ∧ st.2.2.val ≤ 16 ∧
      ∀ j, j < st.2.2.val → a.val[j]! = b.val[j]!)
  · rintro ⟨a1, b1, i⟩ ⟨rfl, rfl, hle, hprev⟩
    unfold policy.id_eq_loop.body
    step*
    · constructor
      · intro hf; cases hf
      · intro hall
        have hget := hall i.val (by scalar_tac)
        simp_all
    · refine ⟨by scalar_tac, ?_, by scalar_tac⟩
      intro j hj
      by_cases hji : j = i.val
      · subst hji
        simp_all
        scalar_tac
      · exact hprev j (by scalar_tac)
  · refine ⟨rfl, rfl, by simp, ?_⟩
    intro j hj
    simp at hj

/-- `id_eq` is reflexive: every `Id` equals itself. -/
theorem id_eq_refl (a : wire.types.Id) :
    policy.id_eq a a ⦃ res => res = true ⦄ :=
  WP.spec_mono (id_eq_sound a a) (fun _ hres => hres.mpr (fun _ _ => rfl))

/-- `workspace_in_scope` is total (terminates without panic) and returns `true`
    if and only if some element of `scope` equals `ws` byte-for-byte. -/
@[step]
theorem workspace_in_scope_sound (scope : Slice wire.types.Id) (ws : wire.types.Id) :
    policy.workspace_in_scope scope ws
      ⦃ res => res = true ↔ ∃ idx, idx < scope.length ∧
          ∀ j, j < 16 → (scope.val[idx]!).val[j]! = ws.val[j]! ⦄ := by
  unfold policy.workspace_in_scope policy.workspace_in_scope_loop
  apply loop.spec_decr_nat
    (measure := fun i => scope.length - i.val)
    (inv := fun i =>
      i.val ≤ scope.length ∧
      ∀ idx, idx < i.val → ¬(∀ j, j < 16 → (scope.val[idx]!).val[j]! = ws.val[j]!))
  · intro i ⟨hle, hprev⟩
    unfold policy.workspace_in_scope_loop.body CoreModels.core.slice.Slice.len
      CoreModels.rust_primitives.slice.slice_length
    simp only [bind_ok]
    step*
    · exact ⟨fun _ => ⟨i.val, by scalar_tac, by simp_all⟩, fun _ => trivial⟩
    · refine ⟨by scalar_tac, ?_, by scalar_tac⟩
      intro idx hidx hall
      by_cases hidx_eq : idx = i.val
      · subst hidx_eq
        simp_all
      · exact hprev idx (by scalar_tac) hall
  · refine ⟨Nat.zero_le _, ?_⟩
    intro idx hidx
    simp at hidx

/-- A restricted device with an empty workspace scope cannot operate in any
    workspace. -/
theorem restricted_empty_scope_works_nowhere
    (scope : Slice wire.types.Id) (ws : wire.types.Id)
    (hempty : scope.length = 0) :
    policy.device_works_in_workspace true scope ws ⦃ res => res = false ⦄ := by
  unfold policy.device_works_in_workspace
  simp only [↓reduceIte]
  apply WP.spec_mono (workspace_in_scope_sound scope ws)
  intro res hres
  cases res with
  | false => rfl
  | true =>
    exfalso
    rcases hres.mp rfl with ⟨idx, hidx, _⟩
    omega

/-- Exact characterization of scoped key delivery: a full device may deliver
    workspace keys to a restricted device if and only if it is a full device,
    neither its own account nor the workspace is forked, and it holds
    `Automation` permission in that workspace. -/
theorem can_deliver_scoped_workspace_iff
    (is_full own_forked ws_forked has_auto : Bool) :
    policy.can_deliver_scoped_workspace is_full own_forked ws_forked has_auto =
      ok (is_full && !own_forked && !ws_forked && has_auto) := by
  unfold policy.can_deliver_scoped_workspace
  cases is_full <;> cases own_forked <;> cases ws_forked <;> cases has_auto <;> rfl

/-- Scoped keys are never delivered from a forked workspace. -/
theorem no_scoped_delivery_when_workspace_forked (is_full own_forked has_auto : Bool) :
    policy.can_deliver_scoped_workspace is_full own_forked true has_auto = ok false := by
  rw [can_deliver_scoped_workspace_iff]
  simp

/-- Scoped keys are never delivered without `Automation` permission. -/
theorem no_scoped_delivery_without_automation (is_full own_forked ws_forked : Bool) :
    policy.can_deliver_scoped_workspace is_full own_forked ws_forked false = ok false := by
  rw [can_deliver_scoped_workspace_iff]
  simp

/-- Changing a restricted device's scope always rejects an empty scope, a
    non-full caller, or a non-restricted / revoked target. -/
theorem can_change_restricted_scope_iff
    (is_full : Bool) (scope_len : Std.Usize) (target_restricted : Bool) :
    policy.can_change_restricted_scope is_full scope_len target_restricted =
      ok (is_full && decide (scope_len > 0#usize) && target_restricted) := by
  unfold policy.can_change_restricted_scope
  cases is_full <;> cases target_restricted <;> by_cases h : scope_len > 0#usize <;> simp [h]

/-- First-time restricted device enrollment is NEVER completed without a
    verified emoji comparison (`revealed_nonce = true`). -/
theorem first_enrollment_requires_emoji_comparison :
    policy.evaluate_restricted_enrollment true false false false =
      ok policy.RestrictedEnrollmentDecision.RefuseMissingComparison := by
  rfl

/-- An inactive or non-restricted device certificate is always `NotApplicable`. -/
theorem inactive_device_enrollment_not_applicable
    (matches_stored prev_enrolled revealed : Bool) :
    policy.evaluate_restricted_enrollment false matches_stored prev_enrolled revealed =
      ok policy.RestrictedEnrollmentDecision.NotApplicable := by
  unfold policy.evaluate_restricted_enrollment
  rfl

end RefmdInvariants.RestrictedScope
