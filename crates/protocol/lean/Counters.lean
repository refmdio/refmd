/- Machine-checked proofs for `policy::reserve_counter_batch`
   (AES-GCM sender counter limit & generation rollover, `crates/protocol/src/policy.rs`). -/
import Invariants.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
open refmd_protocol

namespace RefmdInvariants.Counters

@[step]
private theorem sender_counter_limit_spec :
    policy.SENDER_COUNTER_LIMIT ⦃ lim => lim = 2147483647#u32 ⦄ := by
  unfold policy.SENDER_COUNTER_LIMIT
  step*

/-- Zero-count batches are always rejected. -/
theorem reserve_counter_batch_rejects_zero
    (current : core.option.Option (Std.U32 × Std.U32)) :
    policy.reserve_counter_batch current 0#u32 =
      ok (core.result.Result.Err wire.Error.InvalidValue) := by
  unfold policy.reserve_counter_batch
  simp

/-- Batches larger than `2^31 - 1` are always rejected. -/
theorem reserve_counter_batch_rejects_over_limit
    (current : core.option.Option (Std.U32 × Std.U32))
    (count : Std.U32)
    (hgt : count.val > 2147483647) :
    policy.reserve_counter_batch current count ⦃ res =>
      res = core.result.Result.Err wire.Error.InvalidValue ⦄ := by
  unfold policy.reserve_counter_batch
  have hne : count ≠ 0#u32 := by
    intro h0; subst h0; simp at hgt
  simp only [hne, ↓reduceIte]
  step with sender_counter_limit_spec as ⟨lim, hlim⟩
  subst hlim
  have hgt_u : count > 2147483647#u32 := hgt
  simp [hgt_u]

/-- Total correctness of `reserve_counter_batch`:
    - Never panics or overflows for any `(current, count)`.
    - Every `Ok (g', r')` satisfies `1 ≤ r' ≤ 2^31 - 1`.
    - When `reserved + count ≤ 2^31 - 1`, stays on `g' = g` with `r' = reserved + count`.
    - When `reserved + count > 2^31 - 1` and `g < u32::MAX`, strictly advances `g' = g + 1` with `r' = count`.
    - When `reserved + count > 2^31 - 1` and `g = u32::MAX`, rejects with `Err(InvalidValue)` (never wraps to 0). -/
theorem reserve_counter_batch_spec
    (current : core.option.Option (Std.U32 × Std.U32)) (count : Std.U32) :
    policy.reserve_counter_batch current count ⦃ res =>
      (count.val = 0 ∨ count.val > 2147483647 →
        res = core.result.Result.Err wire.Error.InvalidValue) ∧
      (∀ g' r', res = core.result.Result.Ok (g', r') →
        1 ≤ r'.val ∧ r'.val ≤ 2147483647) ∧
      (∀ g r, current = some (g, r) →
        1 ≤ count.val → count.val ≤ 2147483647 →
        (r.val + count.val ≤ 2147483647 →
          ∃ r', res = core.result.Result.Ok (g, r') ∧ r'.val = r.val + count.val) ∧
        (r.val + count.val > 2147483647 → g.val < U32.max →
          ∃ g', res = core.result.Result.Ok (g', count) ∧ g'.val = g.val + 1) ∧
        (r.val + count.val > 2147483647 → g.val = U32.max →
          res = core.result.Result.Err wire.Error.InvalidValue)) ⦄ := by
  unfold policy.reserve_counter_batch
  by_cases h0 : count = 0#u32
  · subst h0
    simp only [↓reduceIte, WP.spec_ok]
    refine ⟨fun _ => trivial, ?_, ?_⟩
    · intro g' r' h; cases h
    · intro g r _ hge1; simp at hge1
  · simp only [h0, ↓reduceIte]
    step with sender_counter_limit_spec as ⟨lim, hlim⟩
    subst hlim
    by_cases hgt : count > 2147483647#u32
    · simp only [hgt, ↓reduceIte, WP.spec_ok]
      refine ⟨fun _ => trivial, ?_, ?_⟩
      · intro g' r' h; cases h
      · intro g r _ _ hle; have : count.val > 2147483647 := hgt; omega
    · simp only [hgt, ↓reduceIte]
      have hc1 : 1 ≤ count.val := by
        have : count.val ≠ 0 := fun hz => h0 (by scalar_tac)
        omega
      have hc2 : count.val ≤ 2147483647 := by
        have : ¬(count.val > 2147483647) := hgt
        omega
      cases current with
      | none =>
        simp only [WP.spec_ok]
        refine ⟨?_, ?_, ?_⟩
        · rintro (hz | hbig) <;> omega
        · intro g' r' h; injection h with hp; injection hp with _ hr; subst hr; omega
        · intro _ _ h; cases h
      | some p =>
        rcases p with ⟨generation, reserved⟩
        simp only [Aeneas.Std.lift, bind_ok]
        step as ⟨total, htot⟩
        by_cases hle : total <= UScalar.cast .U64 2147483647#u32
        · simp only [hle, ↓reduceIte, WP.spec_ok]
          have htot_val : total.val = reserved.val + count.val := by scalar_tac
          have htot_le : total.val ≤ 2147483647 := by scalar_tac
          have hcast : (UScalar.cast .U32 total).val = total.val := by scalar_tac
          refine ⟨?_, ?_, ?_⟩
          · rintro (hz | hbig) <;> omega
          · intro g' r' h
            injection h with hp; injection hp with _ hr; subst hr
            omega
          · intro g r heq _ _
            injection heq with hp; injection hp with hg hr; subst hg; subst hr
            refine ⟨?_, ?_, ?_⟩
            · intro _
              exact ⟨UScalar.cast .U32 total, rfl, by omega⟩
            · intro hgt' _; omega
            · intro hgt' _; omega
        · simp only [hle, ↓reduceIte]
          have htot_gt : reserved.val + count.val > 2147483647 := by scalar_tac
          have hchecked : CoreModels.core.num.U32.checked_add generation 1#u32 ⦃ o =>
              (generation.val < U32.max → ∃ y, o = some y ∧ y.val = generation.val + 1) ∧
              (generation.val = U32.max → o = none) ⦄ := by
            unfold CoreModels.core.num.U32.checked_add
              CoreModels.core.num.U32.overflowing_add
              CoreModels.rust_primitives.arithmetic.overflowing_add_u32
              UScalar.overflowing_add
            simp only [bind_ok]
            change (if generation.bv.uaddOverflow 1#32 = true
              then ok core.option.Option.None
              else ok (core.option.Option.Some (UScalar.mk (ty := .U32) (generation.bv + 1#32)))) ⦃ _ => _ ⦄
            split_ifs with hov
            · rw [WP.spec_ok]
              refine ⟨?_, fun _ => rfl⟩
              intro hlt
              exfalso
              have hlt' : generation.bv.toNat < 4294967295 := by rw [U32.bv_toNat]; scalar_tac
              have hbv : generation.bv.uaddOverflow 1#32 = false := by
                have : generation.bv < 4294967295#32 := hlt'
                bv_decide
              rw [hbv] at hov; cases hov
            · rw [WP.spec_ok]
              have hovf : generation.bv.uaddOverflow 1#32 = false := by
                cases h : generation.bv.uaddOverflow 1#32 <;> simp_all
              have hlt' : generation.bv.toNat < 4294967295 := by
                have : generation.bv < 4294967295#32 := by bv_decide
                exact this
              have hsum : (generation.bv + 1#32).toNat = generation.bv.toNat + 1 := by
                bv_omega
              refine ⟨?_, ?_⟩
              · intro _
                refine ⟨(generation.bv + 1#32)#uscalar, rfl, ?_⟩
                rw [← U32.bv_toNat]
                change (generation.bv + 1#32).toNat = generation.val + 1
                rw [hsum, U32.bv_toNat]
              · intro hmax
                have : generation.bv.toNat = 4294967295 := by rw [U32.bv_toNat]; scalar_tac
                omega
          apply WP.spec_bind hchecked
          rintro o ⟨ho_lt, ho_max⟩
          unfold CoreModels.core.option.Option.ok_or
            CoreModels.core.result.Result.Insts.CoreOpsTry_traitTry.branch
            CoreModels.core.result.Result.Insts.CoreOpsTry_traitTryTResultInfallibleE.branch
            CoreModels.core.result.Result.Insts.CoreOpsTry_traitFromResidualResultNeverE.from_residual
            CoreModels.core.result.Result.Insts.CoreOpsTry_traitFromResidualResultInfallibleE.from_residual
            CoreModels.core.convert.From.Blanket
            CoreModels.core.convert.From.Blanket.from
          cases o with
          | some val =>
            simp only [bind_ok, WP.spec_ok]
            have hgen_lt : generation.val < U32.max := by
              by_contra hge
              have hmax : generation.val = U32.max := by scalar_tac
              have hnone := ho_max hmax
              cases hnone
            rcases ho_lt hgen_lt with ⟨y, hyeq, hyval⟩
            injection hyeq with hy; subst hy
            refine ⟨?_, ?_, ?_⟩
            · rintro (hz | hbig) <;> omega
            · intro g' r' h
              injection h with hp; injection hp with _ hr; subst hr
              omega
            · intro g r heq _ _
              injection heq with hp; injection hp with hg hr; subst hg; subst hr
              refine ⟨?_, ?_, ?_⟩
              · intro hle'; omega
              · intro _ _; exact ⟨val, rfl, hyval⟩
              · intro _ hmax; omega
          | none =>
            simp only [bind_ok, WP.spec_ok]
            have hgen_max : generation.val = U32.max := by
              by_contra hne
              have hlt : generation.val < U32.max := by scalar_tac
              rcases ho_lt hlt with ⟨_, hsome, _⟩
              cases hsome
            refine ⟨?_, ?_, ?_⟩
            · rintro (hz | hbig) <;> omega
            · intro g' r' h; cases h
            · intro g r heq _ _
              injection heq with hp; injection hp with hg hr; subst hg; subst hr
              refine ⟨?_, ?_, ?_⟩
              · intro hle'; omega
              · intro _ hlt'; omega
              · intro _ _; trivial

end RefmdInvariants.Counters
