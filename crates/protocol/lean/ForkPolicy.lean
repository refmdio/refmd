/- Machine-checked proofs for fork & rollback detection (`crates/protocol/src/policy.rs`). -/
import Invariants.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
open refmd_protocol

namespace RefmdInvariants.ForkPolicy

/-- `classify_auth_entry_fork` is total (never panics or overflows, including
    at `current_sequence = u64::MAX`) and classifies every case accurately. -/
theorem classify_auth_entry_fork_spec
    (entry_seq current_seq : Std.U64) (matches_accepted : Bool) :
    policy.classify_auth_entry_fork entry_seq current_seq matches_accepted ⦃ res =>
      (entry_seq <= current_seq ∧ matches_accepted = true →
        res = policy.AuthEntryFork.None) ∧
      (entry_seq <= current_seq ∧ matches_accepted = false →
        res = policy.AuthEntryFork.SecondEntry) ∧
      (current_seq < core.num.U64.MAX ∧ entry_seq.val = current_seq.val + 1 →
        res = policy.AuthEntryFork.OtherHistory) ⦄ := by
  unfold policy.classify_auth_entry_fork
  by_cases hle : entry_seq <= current_seq
  · cases matches_accepted
    · simp [hle]
      intro _ hsucc
      have : entry_seq.val ≤ current_seq.val := hle
      omega
    · simp [hle]
      intro _ hsucc
      have : entry_seq.val ≤ current_seq.val := hle
      omega
  · simp only [hle, ↓reduceIte]
    by_cases hmax : current_seq < core.num.U64.MAX
    · simp only [hmax, ↓reduceIte]
      have hlt : current_seq.val < U64.max := by
        unfold core.num.U64.MAX at hmax
        scalar_tac
      step*
    · simp [hmax]

/-- Replaying an already-accepted authorization entry is never classified as a fork. -/
theorem accepted_replay_is_no_fork (entry_seq current_seq : Std.U64)
    (hle : entry_seq <= current_seq) :
    policy.classify_auth_entry_fork entry_seq current_seq true =
      ok policy.AuthEntryFork.None := by
  unfold policy.classify_auth_entry_fork
  simp [hle]

/-- Any differing authorization entry at an already-accepted sequence number is
    always classified as `SecondEntry`. -/
theorem conflicting_past_entry_is_second_entry (entry_seq current_seq : Std.U64)
    (hle : entry_seq <= current_seq) :
    policy.classify_auth_entry_fork entry_seq current_seq false =
      ok policy.AuthEntryFork.SecondEntry := by
  unfold policy.classify_auth_entry_fork
  simp [hle]

/-- Fail-closed C4 refusal: if the device's own account, the target workspace,
    or the target account is forked, `should_refuse_forked` returns `true`. -/
theorem should_refuse_forked_iff (own ws target : Bool) :
    policy.should_refuse_forked own ws target = ok (own || ws || target) := by
  unfold policy.should_refuse_forked
  cases own <;> cases ws <;> cases target <;> rfl

/-- Outbox hold: queued submissions are held whenever either the scope or this
    device's own account is forked. -/
theorem should_hold_outbox_iff (scope_forked own_forked : Bool) :
    policy.should_hold_outbox scope_forked own_forked = ok (scope_forked || own_forked) := by
  unfold policy.should_hold_outbox
  cases scope_forked <;> cases own_forked <;> rfl

end RefmdInvariants.ForkPolicy
