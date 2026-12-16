/- Machine-checked proofs for RFC 9162 Merkle split, canonical hash ordering,
   and Condorcet-free lexicographic snapshot dominance (`crates/protocol/src/policy.rs`). -/
import Invariants.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
open refmd_protocol

namespace RefmdInvariants.MerkleAndOrdering

private theorem list_getElem!_eq {α : Type _} [Inhabited α] (l : List α) (i : Nat)
    (h : i < l.length) : l[i]! = l[i] := by
  rw [List.getElem!_eq_getElem?_getD, List.getElem?_eq_getElem h]; rfl

/-- `merkle_split` is total (never panics or overflows, including at `usize::MAX`).
    For `size < 2`, returns `0`; for `size >= 2`, returns the unique largest
    power of two strictly smaller than `size` (`∃ k, s = 2^k ∧ s < size ≤ 2*s`). -/
theorem merkle_split_spec (size : Std.Usize) :
    policy.merkle_split size ⦃ s =>
      (size.val < 2 → s.val = 0) ∧
      (2 ≤ size.val →
        1 ≤ s.val ∧ s.val < size.val ∧ size.val ≤ 2 * s.val ∧ ∃ k : Nat, s.val = 2 ^ k) ⦄ := by
  unfold policy.merkle_split
  by_cases hsmall : size < 2#usize
  · simp only [hsmall, ↓reduceIte, WP.spec_ok]
    exact ⟨fun _ => rfl, fun hge => by have : size.val < 2 := hsmall; omega⟩
  · simp only [hsmall, ↓reduceIte]
    have hge2 : 2 ≤ size.val := by have : ¬(size.val < 2) := hsmall; omega
    unfold policy.merkle_split_loop
    apply loop.spec_decr_nat
      (measure := fun sp => size.val - sp.val)
      (inv := fun sp =>
        1 ≤ sp.val ∧ sp.val < size.val ∧ ∃ k : Nat, sp.val = 2 ^ k)
    · intro sp ⟨h1, hlt, ⟨k, hk⟩⟩
      unfold policy.merkle_split_loop.body
      step*
      · refine ⟨by scalar_tac, by scalar_tac, ⟨k + 1, ?_⟩, by scalar_tac⟩
        have hsum : split1.val = sp.val + sp.val := by scalar_tac
        rw [hsum, hk, Nat.pow_succ, Nat.mul_two]
      · exact ⟨fun h => by omega, fun _ => ⟨h1, hlt, by scalar_tac, ⟨k, hk⟩⟩⟩
    · exact ⟨by decide, by scalar_tac, ⟨0, by decide⟩⟩

/-- Exact lexicographic specification of `hash_lt`: terminates without panic
    and returns `true` iff there is a first differing byte index `j < 48` where
    `a[j] < b[j]`. -/
@[step]
theorem hash_lt_spec (a b : wire.types.Hash) :
    policy.hash_lt a b ⦃ res =>
      res = true ↔
        ∃ j, j < 48 ∧ (∀ k, k < j → a.val[k]! = b.val[k]!) ∧ a.val[j]!.val < b.val[j]!.val ⦄ := by
  unfold policy.hash_lt policy.hash_lt_loop
  apply loop.spec_decr_nat
    (measure := fun st => 48 - st.2.2.val)
    (inv := fun st =>
      st.1 = a ∧ st.2.1 = b ∧ st.2.2.val ≤ 48 ∧
      ∀ k, k < st.2.2.val → a.val[k]! = b.val[k]!)
  · rintro ⟨a1, b1, i⟩ ⟨rfl, rfl, hle, hprev⟩
    dsimp at hle hprev
    unfold policy.hash_lt_loop.body
    by_cases hlt : i < 48#usize
    · simp only [hlt, ↓reduceIte]
      step*
      · constructor
        · intro _
          refine ⟨i.val, by scalar_tac, hprev, ?_⟩
          rw [list_getElem!_eq a1.val i.val (by scalar_tac),
              list_getElem!_eq b1.val i.val (by scalar_tac),
              ← i1_post1, ← i2_post1]
          scalar_tac
        · intro _; trivial
      · constructor
        · intro hf; cases hf
        · rintro ⟨j, hj48, heq_before, hlt_j⟩
          by_cases hji : j < i.val
          · have heq := hprev j hji
            rw [heq] at hlt_j; omega
          · by_cases hje : j = i.val
            · subst hje
              rw [list_getElem!_eq a1.val i.val (by scalar_tac),
                  list_getElem!_eq b1.val i.val (by scalar_tac),
                  ← i1_post1, ← i2_post1] at hlt_j
              scalar_tac
            · have heq := heq_before i.val (by omega)
              rw [list_getElem!_eq a1.val i.val (by scalar_tac),
                  list_getElem!_eq b1.val i.val (by scalar_tac),
                  ← i1_post1, ← i2_post1] at heq
              have : i1.val = i2.val := congrArg UScalar.val heq
              scalar_tac
      · refine ⟨by scalar_tac, ?_, by scalar_tac⟩
        intro k hk
        by_cases hki : k = i.val
        · subst hki
          rw [list_getElem!_eq a1.val i.val (by scalar_tac),
              list_getElem!_eq b1.val i.val (by scalar_tac),
              ← i1_post1, ← i2_post1]
          scalar_tac
        · exact hprev k (by scalar_tac)
    · simp only [hlt, ↓reduceIte, WP.spec_ok]
      constructor
      · intro hf; cases hf
      · rintro ⟨j, hj48, _, hlt_j⟩
        have heq := hprev j (by scalar_tac)
        rw [heq] at hlt_j; omega
  · refine ⟨rfl, rfl, by simp, ?_⟩
    intro k hk; simp at hk

/-- `hash_lt` is irreflexive (`hash_lt a a = false`). -/
theorem hash_lt_irrefl (a : wire.types.Hash) :
    policy.hash_lt a a ⦃ res => res = false ⦄ := by
  apply WP.spec_mono (hash_lt_spec a a)
  intro res hres
  cases res with
  | false => rfl
  | true =>
    exfalso
    rcases hres.mp rfl with ⟨j, _, _, hlt⟩
    omega

/-- `is_strictly_sorted_hashes` is total and returns `true` iff every adjacent
    pair in `hashes` is strictly ordered (`hash_lt hashes[i-1] hashes[i]`). -/
theorem is_strictly_sorted_hashes_spec (hashes : Slice wire.types.Hash) :
    policy.is_strictly_sorted_hashes hashes ⦃ res =>
      res = true ↔
        ∀ idx, 1 ≤ idx → idx < hashes.length →
          ∃ j, j < 48 ∧
            (∀ k, k < j → (hashes.val[idx - 1]!).val[k]! = (hashes.val[idx]!).val[k]!) ∧
            (hashes.val[idx - 1]!).val[j]!.val < (hashes.val[idx]!).val[j]!.val ⦄ := by
  unfold policy.is_strictly_sorted_hashes policy.is_strictly_sorted_hashes_loop
  apply loop.spec_decr_nat
    (measure := fun i => hashes.length - i.val)
    (inv := fun i =>
      1 ≤ i.val ∧
      ∀ idx, 1 ≤ idx → idx < i.val → idx < hashes.length →
        ∃ j, j < 48 ∧
          (∀ k, k < j → (hashes.val[idx - 1]!).val[k]! = (hashes.val[idx]!).val[k]!) ∧
          (hashes.val[idx - 1]!).val[j]!.val < (hashes.val[idx]!).val[j]!.val)
  · intro i ⟨hi1, hprev⟩
    unfold policy.is_strictly_sorted_hashes_loop.body
      CoreModels.core.slice.Slice.len CoreModels.rust_primitives.slice.slice_length
    simp only [bind_ok]
    by_cases hlt : i < hashes.len
    · simp only [hlt, ↓reduceIte]
      step*
      · refine ⟨by scalar_tac, ?_, by scalar_tac⟩
        intro idx hidx1 hidx_lt hidx_len
        by_cases hi : idx = i.val
        · subst hi
          rw [list_getElem!_eq hashes.val (i.val - 1) (by scalar_tac),
              list_getElem!_eq hashes.val i.val (by scalar_tac)]
          have hb_iff : (b = true) ↔
              ∃ j < 48,
                (∀ k < j, (hashes.val[i.val - 1]'(by scalar_tac)).val[k]! =
                          (hashes.val[i.val]'(by scalar_tac)).val[k]!) ∧
                ((hashes.val[i.val - 1]'(by scalar_tac)).val[j]!).val <
                ((hashes.val[i.val]'(by scalar_tac)).val[j]!).val := by
            simpa [h_post1, h1_post1, i2_post] using b_post
          exact hb_iff.mp (by assumption)
        · exact hprev idx hidx1 (by scalar_tac) hidx_len
      · constructor
        · intro hf; cases hf
        · intro hall
          have hspec := hall i.val hi1 (by scalar_tac)
          rw [list_getElem!_eq hashes.val (i.val - 1) (by scalar_tac),
              list_getElem!_eq hashes.val i.val (by scalar_tac)] at hspec
          have hb_iff : (b = true) ↔
              ∃ j < 48,
                (∀ k < j, (hashes.val[i.val - 1]'(by scalar_tac)).val[k]! =
                          (hashes.val[i.val]'(by scalar_tac)).val[k]!) ∧
                ((hashes.val[i.val - 1]'(by scalar_tac)).val[j]!).val <
                ((hashes.val[i.val]'(by scalar_tac)).val[j]!).val := by
            simpa [h_post1, h1_post1, i2_post] using b_post
          have htrue : b = true := hb_iff.mpr hspec
          simp_all
    · simp only [hlt, ↓reduceIte, WP.spec_ok]
      constructor
      · intro _ idx hidx1 hidx_len
        exact hprev idx hidx1 (by scalar_tac) hidx_len
      · intro _; trivial
  · refine ⟨by decide, ?_⟩
    intro idx h1 hlt _
    have hlt1 : idx < 1 := by simpa using hlt
    omega

/-- Condorcet-free lexicographic dominance (`snapshot_lex_dominates`):
    given ANY two reflexive transitive preorders `cov` and `auth`,
    `snapshot_lex_dominates` is irreflexive, asymmetric, and transitive
    (strict partial order — Condorcet cycles are mathematically impossible). -/
theorem snapshot_lex_dominates_strict_partial_order
    {α : Type _} (cov auth : α → α → Bool)
    (hcov_refl : ∀ x, cov x x = true)
    (hcov_trans : ∀ x y z, cov x y = true → cov y z = true → cov x z = true)
    (hauth_trans : ∀ x y z, auth x y = true → auth y z = true → auth x z = true) :
    (∀ x, policy.snapshot_lex_dominates (cov x x) (cov x x) (auth x x) (auth x x) = ok false) ∧
    (∀ x y,
      policy.snapshot_lex_dominates (cov x y) (cov y x) (auth x y) (auth y x) = ok true →
      policy.snapshot_lex_dominates (cov y x) (cov x y) (auth y x) (auth x y) = ok false) ∧
    (∀ x y z,
      policy.snapshot_lex_dominates (cov x y) (cov y x) (auth x y) (auth y x) = ok true →
      policy.snapshot_lex_dominates (cov y z) (cov z y) (auth y z) (auth z y) = ok true →
      policy.snapshot_lex_dominates (cov x z) (cov z x) (auth x z) (auth z x) = ok true) := by
  refine ⟨?_, ?_, ?_⟩
  · intro x
    unfold policy.snapshot_lex_dominates
    rw [hcov_refl x]
    cases auth x x <;> rfl
  · intro x y hxy
    unfold policy.snapshot_lex_dominates at hxy ⊢
    cases h1 : cov x y <;> cases h2 : cov y x <;> cases h3 : auth x y <;> cases h4 : auth y x
    all_goals simp_all
  · intro x y z hxy hyz
    unfold policy.snapshot_lex_dominates at hxy hyz ⊢
    have hok_false_ne : (ok false : RustM Bool) ≠ ok true := by
      intro h
      have hs : WP.spec (ok false) (· = false) := (WP.spec_ok false).mpr rfl
      rw [h, WP.spec_ok] at hs
      cases hs
    cases hxy_c : cov x y with
    | false => rw [hxy_c] at hxy; exact absurd hxy hok_false_ne
    | true =>
      cases hyz_c : cov y z with
      | false => rw [hyz_c] at hyz; exact absurd hyz hok_false_ne
      | true =>
        have hxz_c : cov x z = true := hcov_trans x y z hxy_c hyz_c
        rw [hxz_c]
        cases hzx_c : cov z x with
        | false => rfl
        | true =>
          have hyx_c : cov y x = true := hcov_trans y z x hyz_c hzx_c
          have hzy_c : cov z y = true := hcov_trans z x y hzx_c hxy_c
          rw [hxy_c, hyx_c] at hxy
          rw [hyz_c, hzy_c] at hyz
          cases hxy_a : auth x y with
          | false => rw [hxy_a] at hxy; exact absurd hxy hok_false_ne
          | true =>
            cases hyz_a : auth y z with
            | false => rw [hyz_a] at hyz; exact absurd hyz hok_false_ne
            | true =>
              cases hyx_a : auth y x with
              | true => rw [hxy_a, hyx_a] at hxy; exact absurd hxy hok_false_ne
              | false =>
                have hxz_a : auth x z = true := hauth_trans x y z hxy_a hyz_a
                have hzx_a : auth z x = false := by
                  cases hz : auth z x with
                  | false => rfl
                  | true =>
                    have := hauth_trans y z x hyz_a hz
                    rw [this] at hyx_a; cases hyx_a
                simp [hxz_a, hzx_a]

end RefmdInvariants.MerkleAndOrdering
