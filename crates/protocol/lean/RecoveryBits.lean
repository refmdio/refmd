/- Machine-checked proofs for recovery key 280-bit Crockford Base32 packing
   and 4-bit zero-padding enforcement (`crates/protocol/src/policy.rs`). -/
import Invariants.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
open refmd_protocol

namespace RefmdInvariants.RecoveryBits

private theorem list_getElem!_eq {α : Type _} [Inhabited α] (l : List α) (i : Nat)
    (h : i < l.length) : l[i]! = l[i] := by
  rw [List.getElem!_eq_getElem?_getD, List.getElem?_eq_getElem h]; rfl

private theorem bv8_pack_step (v x : BitVec 8) (hv : v.toNat < 16) :
    ((v <<< 1) ||| (x &&& 1#8)).toNat ≤ 2 * v.toNat + 1 := by
  have h1 : (v <<< 1) ||| (x &&& 1#8) ≤ v + v + 1#8 := by
    have hv' : v < 16#8 := hv
    bv_decide
  have h2 : (v + v + 1#8).toNat = 2 * v.toNat + 1 := by bv_omega
  have h3 : ((v <<< 1) ||| (x &&& 1#8)).toNat ≤ (v + v + 1#8).toNat := h1
  omega

/-- `pack_recovery_five_bits` never panics for any `index < 56` and always
    returns a valid 5-bit Base32 alphabet index (`< 32`). -/
theorem pack_recovery_five_bits_bounded
    (bytes : Array Std.U8 35#usize) (index : Std.Usize) (hidx : index.val < 56) :
    policy.pack_recovery_five_bits bytes index ⦃ val => val.val < 32 ⦄ := by
  unfold policy.pack_recovery_five_bits policy.pack_recovery_five_bits_loop
  apply loop.spec_decr_nat
    (measure := fun st => 5 - st.2.val)
    (inv := fun st => st.2.val ≤ 5 ∧ st.1.val < 2 ^ st.2.val)
  · rintro ⟨val, bit⟩ ⟨hle, hbound⟩
    dsimp at hle hbound
    unfold policy.pack_recovery_five_bits_loop.body
    by_cases hlt : bit < 5#usize
    · simp only [hlt, ↓reduceIte]
      have hpos : index.val * 5 + bit.val < 280 := by scalar_tac
      have hbyte : (index.val * 5 + bit.val) / 8 < 35 := by omega
      have hshift : 7 - (index.val * 5 + bit.val) % 8 < 8 := by omega
      have hval16 : val.val < 16 := by
        have hlt4 : bit.val ≤ 4 := by scalar_tac
        have hpow : 2 ^ bit.val ≤ 16 := by
          have : bit.val = 0 ∨ bit.val = 1 ∨ bit.val = 2 ∨ bit.val = 3 ∨ bit.val = 4 := by omega
          rcases this with h | h | h | h | h <;> simp [h]
        omega
      step*
      refine ⟨by scalar_tac, ?_, by scalar_tac⟩
      have hbit_next : bit1.val = bit.val + 1 := by scalar_tac
      rw [hbit_next, Nat.pow_succ, Nat.mul_two]
      have hval_le : value1.val ≤ 2 * val.val + 1 := by
        have hstep := bv8_pack_step val.bv i3.bv (by rw [U8.bv_toNat]; exact hval16)
        have hbv_nat : value1.bv.toNat = ((val.bv <<< 1) ||| (i3.bv &&& 1#8)).toNat := by
          have h1 : value1.bv.toNat = (i4.bv ||| set.bv).toNat := congrArg BitVec.toNat value1_post1
          have h2 : i4.bv = val.bv <<< 1 := i4_post1
          have h3 : set.bv = i3.bv &&& 1#8 := set_post1
          rw [h1, h2, h3]
        rw [← U8.bv_toNat, hbv_nat, ← U8.bv_toNat val]
        exact hstep
      omega
    · simp only [hlt, ↓reduceIte, WP.spec_ok]
      have h5 : bit.val = 5 := by scalar_tac
      rw [h5] at hbound
      exact hbound
  · exact ⟨by simp, by simp⟩

/-- Inner bit-scatter loop of `unpack_recovery_280` terminates without panic
    for any `index < 56` and any `bits : Array U8 35`. -/
@[step]
private theorem unpack_inner_total
    (bits : Array Std.U8 35#usize) (index : Std.Usize) (value : Std.U8)
    (hidx : index.val < 56) :
    policy.unpack_recovery_280_loop0_loop0 bits index value 0#usize ⦃ _ => True ⦄ := by
  unfold policy.unpack_recovery_280_loop0_loop0
  apply loop.spec_decr_nat
    (measure := fun st => 5 - st.2.val)
    (inv := fun st => st.2.val ≤ 5)
  · rintro ⟨cur, bit⟩ hle
    dsimp at hle
    unfold policy.unpack_recovery_280_loop0_loop0.body
    by_cases hlt : bit < 5#usize
    · simp only [hlt, ↓reduceIte]
      have hpos : index.val * 5 + bit.val < 280 := by scalar_tac
      have hbyte : (index.val * 5 + bit.val) / 8 < 35 := by omega
      have hshift : (index.val * 5 + bit.val) % 8 < 8 := by omega
      step as ⟨i, hi, _⟩
      step as ⟨i1, _, _, _⟩
      step as ⟨i2, _, _⟩
      by_cases hi2 : i2 = 1#u8
      · simp only [hi2, ↓reduceIte]
        step*
      · simp only [hi2, ↓reduceIte, bind_ok]
        step*
    · simp [hlt]
  · simp

private theorem seq_remove_zero_spec {T : Type _} (s : _root_.rust_primitives.sequence.Seq T)
    (hne : 0 < (s : Slice T).length) :
    CoreModels.rust_primitives.sequence.seq_remove s 0#usize ⦃ p =>
      (p.2 : Slice T).length + 1 = (s : Slice T).length ⦄ := by
  dsimp only [CoreModels.rust_primitives.sequence.seq_remove]
  have hlt : (0#usize).val < (s : Slice T).val.length := hne
  simp only [hlt, ↓reduceDIte, WP.spec_ok]
  rw [Slice.length, Slice.from_val, List.length_append, List.length_take, List.length_drop]
  change min (0#usize).val (s : Slice T).length + ((s : Slice T).length - ((0#usize).val + 1)) + 1 =
    (s : Slice T).length
  have h0 : (0#usize).val = 0 := rfl
  rw [h0]
  omega

private theorem array_repeat_go_total (N : Std.Usize) (n : Nat)
    (s : _root_.rust_primitives.sequence.Seq Std.U8) (hlen : n ≤ (s : Slice Std.U8).length) :
    CoreModels.rust_primitives.slice.array_from_fn_go
      (CoreModels.core.array.repeat.closure.Insts.CoreOpsFunctionFnMutTupleUsizeT N
        CoreModels.core.U8.Insts.CoreCloneClone) s n ⦃ p =>
      p.1.length = n ∧ (p.2 : Slice Std.U8).length + n = (s : Slice Std.U8).length ⦄ := by
  induction n generalizing s with
  | zero =>
    rw [CoreModels.rust_primitives.slice.array_from_fn_go]
    simp
  | succ k ih =>
    rw [CoreModels.rust_primitives.slice.array_from_fn_go]
    apply WP.spec_bind (ih s (by omega))
    rintro ⟨xs, s'⟩ ⟨hxs, hs'⟩
    dsimp at hxs hs'
    simp only [Slice.length] at hlen hs'
    have hcall :
        (CoreModels.core.array.repeat.closure.Insts.CoreOpsFunctionFnMutTupleUsizeT N
          CoreModels.core.U8.Insts.CoreCloneClone).call_mut s' ⟨BitVec.ofNat _ k⟩ ⦃ p =>
          (p.2 : Slice Std.U8).val.length + 1 = (s' : Slice Std.U8).val.length ⦄ := by
      dsimp only [CoreModels.core.array.repeat.closure.Insts.CoreOpsFunctionFnMutTupleUsizeT,
        CoreModels.core.array.repeat.closure.Insts.CoreOpsFunctionFnMutTupleUsizeT.call_mut]
      apply WP.spec_bind (seq_remove_zero_spec s' (by simp only [Slice.length]; omega))
      rintro ⟨t, s''⟩ hs''
      exact (WP.spec_ok (t, s'')).mpr hs''
    apply WP.spec_bind hcall
    rintro ⟨t, s''⟩ hs''
    dsimp at hs''
    rw [WP.spec_ok]
    refine ⟨?_, ?_⟩
    · simp only [List.length_append, List.length_singleton]; omega
    · simp only [Slice.length]; omega

private theorem seq_create_35_zero_spec :
    CoreModels.rust_primitives.sequence.seq_create CoreModels.core.U8.Insts.CoreCloneClone 0#u8 35#usize
      ⦃ s => (s : Slice Std.U8).length = 35 ⦄ := by
  dsimp only [CoreModels.rust_primitives.sequence.seq_create]
  have hclone : CoreModels.core.U8.Insts.CoreCloneClone.clone 0#u8 = ok 0#u8 := rfl
  have hmap : ∀ m : Nat,
      (List.replicate m (0#u8)).mapM CoreModels.core.U8.Insts.CoreCloneClone.clone =
        ok (List.replicate m 0#u8) := by
    intro m
    induction m with
    | zero => rfl
    | succ m ih =>
      rw [List.replicate_succ, List.mapM_cons, hclone, ih]
      change (pure (0#u8) : RustM Std.U8) >>= (fun a => (pure (List.replicate m 0#u8) : RustM (List Std.U8)) >>= fun b => pure (a :: b)) =
        pure (0#u8 :: List.replicate m 0#u8)
      simp
  have h35_ne : (35#usize).val ≠ 0 := by decide
  have h35_sub : (35#usize).val - 1 = 34 := by decide
  have h35_le : ((List.replicate 34 (0#u8)) ++ [0#u8]).length ≤ Usize.max := by
    simp; scalar_tac
  simp only [h35_ne, ↓reduceIte, h35_sub, hmap]
  change (if h : ((List.replicate 34 (0#u8)) ++ [0#u8]).length ≤ Usize.max
    then ok (Slice.from ((List.replicate 34 (0#u8)) ++ [0#u8]) h) else fail .panic) ⦃ _ => _ ⦄
  simp only [h35_le, ↓reduceDIte, WP.spec_ok]
  rfl

@[step]
private theorem array_repeat_35_zero_total :
    CoreModels.core.array.repeat 35#usize CoreModels.core.U8.Insts.CoreCloneClone 0#u8 ⦃ _ => True ⦄ := by
  unfold CoreModels.core.array.repeat
  apply WP.spec_bind seq_create_35_zero_spec
  intro s hs
  unfold CoreModels.rust_primitives.slice.array_from_fn
  apply WP.spec_bind (array_repeat_go_total 35#usize (35#usize).val s (by scalar_tac))
  rintro ⟨xs, _⟩ ⟨hxs, _⟩
  simp [hxs]

/-- `unpack_recovery_280` is total (never panics for any 56-byte array), rejects
    any out-of-range symbol (`>= 32`), and guarantees that every `Ok bits` has
    strictly zero 4-bit padding (`bits[32] >>> 4 = 0`). -/
theorem unpack_recovery_280_spec (values : Array Std.U8 56#usize) :
    policy.unpack_recovery_280 values ⦃ res =>
      (∀ k, k < 56 → values.val[k]!.val ≥ 32 →
        res = core.result.Result.Err wire.Error.InvalidValue) ∧
      (∀ bits, res = core.result.Result.Ok bits →
        (bits.val[32]! >>> 4#i32) = ok 0#u8) ⦄ := by
  unfold policy.unpack_recovery_280
  apply WP.spec_bind array_repeat_35_zero_total
  intro bits _
  unfold policy.unpack_recovery_280_loop0
  apply loop.spec_decr_nat
    (measure := fun st => 56 - st.2.val)
    (inv := fun st =>
      st.2.val ≤ 56 ∧
      ∀ k, k < st.2.val → values.val[k]!.val < 32)
  · rintro ⟨cur, idx⟩ ⟨hle, hvalid⟩
    dsimp at hle hvalid
    unfold policy.unpack_recovery_280_loop0.body
    by_cases hlt : idx < 56#usize
    · simp only [hlt, ↓reduceIte]
      step as ⟨value, hval_lt, hval_eq⟩
      by_cases hge : value >= 32#u8
      · simp only [hge, ↓reduceIte, WP.spec_ok]
        exact ⟨fun _ _ _ => trivial, fun _ h => by cases h⟩
      · simp only [hge, ↓reduceIte]
        step*
        refine ⟨by scalar_tac, ?_, by scalar_tac⟩
        intro k hk
        by_cases hki : k = idx.val
        · subst hki
          rw [list_getElem!_eq values.val idx.val (by scalar_tac), ← hval_eq]
          scalar_tac
        · exact hvalid k (by scalar_tac)
    · simp only [hlt, ↓reduceIte]
      step as ⟨i, hi_lt, hi_eq⟩
      step as ⟨i1, hi1_val, hi1_bv, hi1_lt⟩
      cases hne : (i1 != 0#u8) with
      | true =>
        simp only [↓reduceIte, WP.spec_ok]
        exact ⟨fun _ _ _ => trivial, fun _ h => by cases h⟩
      | false =>
        simp only [Bool.false_eq_true, ↓reduceIte, WP.spec_ok]
        refine ⟨?_, ?_⟩
        · intro k hk hge
          have := hvalid k (by scalar_tac)
          omega
        · intro bits' hok
          injection hok with heq
          subst heq
          rw [list_getElem!_eq cur.val 32 (by scalar_tac), ← hi_eq]
          have hi1_zero : i1 = 0#u8 := by
            simp at hne; exact hne
          have hshift : (i >>> 4#i32) = ok i1 := by
            unfold HShiftRight.hShiftRight instHShiftRightUScalarIScalarRustM
              UScalar.shiftRight_IScalar UScalar.shiftRight
            have h4 : (4#i32).toNat < UScalarTy.U8.numBits := by decide
            have hge0 : (4#i32).val ≥ 0 := by decide
            simp only [h4, hge0, ↓reduceIte]
            congr 1
            apply UScalar.val_eq_imp
            rw [hi1_val]; rfl
          rw [hshift, hi1_zero]
  · refine ⟨by simp, ?_⟩
    intro k hk; simp at hk

end RefmdInvariants.RecoveryBits
