/- Machine-checked proofs for strict loopback host validation and federated
   handle localpart syntax validation (`crates/protocol/src/policy.rs`). -/
import Invariants.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
open refmd_protocol

namespace RefmdInvariants.Validators

private theorem list_getElem!_eq {α : Type _} [Inhabited α] (l : List α) (i : Nat)
    (h : i < l.length) : l[i]! = l[i] := by
  rw [List.getElem!_eq_getElem?_getD, List.getElem?_eq_getElem h]; rfl

/-- `has_forbidden_host_byte` is total and returns `true` iff any byte in
    `bytes` is `@`, `/`, `\`, `?`, `#`, or `≤ 32` (control/whitespace). -/
@[step]
theorem has_forbidden_host_byte_spec (bytes : Slice Std.U8) :
    policy.has_forbidden_host_byte bytes ⦃ res =>
      res = true ↔
        ∃ k, k < bytes.length ∧
          (bytes.val[k]! = 64#u8 ∨ bytes.val[k]! = 47#u8 ∨ bytes.val[k]! = 92#u8 ∨
           bytes.val[k]! = 63#u8 ∨ bytes.val[k]! = 35#u8 ∨ bytes.val[k]!.val ≤ 32) ⦄ := by
  unfold policy.has_forbidden_host_byte policy.has_forbidden_host_byte_loop
  apply loop.spec_decr_nat
    (measure := fun k => bytes.length - k.val)
    (inv := fun k =>
      k.val ≤ bytes.length ∧
      ∀ j, j < k.val →
        ¬(bytes.val[j]! = 64#u8 ∨ bytes.val[j]! = 47#u8 ∨ bytes.val[j]! = 92#u8 ∨
          bytes.val[j]! = 63#u8 ∨ bytes.val[j]! = 35#u8 ∨ bytes.val[j]!.val ≤ 32))
  · intro k ⟨hle, hprev⟩
    unfold policy.has_forbidden_host_byte_loop.body
      CoreModels.core.slice.Slice.len CoreModels.rust_primitives.slice.slice_length
    simp only [bind_ok]
    by_cases hlt : k < bytes.len
    · simp only [hlt, ↓reduceIte]
      step*
      · exact ⟨fun _ => ⟨k.val, by scalar_tac, by rw [list_getElem!_eq bytes.val k.val (by scalar_tac), ← b_post1]; simp_all⟩, fun _ => trivial⟩
      · exact ⟨fun _ => ⟨k.val, by scalar_tac, by rw [list_getElem!_eq bytes.val k.val (by scalar_tac), ← b_post1]; simp_all⟩, fun _ => trivial⟩
      · exact ⟨fun _ => ⟨k.val, by scalar_tac, by rw [list_getElem!_eq bytes.val k.val (by scalar_tac), ← b_post1]; simp_all⟩, fun _ => trivial⟩
      · exact ⟨fun _ => ⟨k.val, by scalar_tac, by rw [list_getElem!_eq bytes.val k.val (by scalar_tac), ← b_post1]; simp_all⟩, fun _ => trivial⟩
      · exact ⟨fun _ => ⟨k.val, by scalar_tac, by rw [list_getElem!_eq bytes.val k.val (by scalar_tac), ← b_post1]; simp_all⟩, fun _ => trivial⟩
      · exact ⟨fun _ => ⟨k.val, by scalar_tac, by right; right; right; right; right; rw [list_getElem!_eq bytes.val k.val (by scalar_tac), ← b_post1]; scalar_tac⟩, fun _ => trivial⟩
      · refine ⟨by scalar_tac, ?_, by scalar_tac⟩
        intro j hj hbad
        by_cases hjk : j = k.val
        · subst hjk
          rw [list_getElem!_eq bytes.val k.val (by scalar_tac), ← b_post1] at hbad
          rcases hbad with h | h | h | h | h | h
          · exact absurd h (by assumption)
          · exact absurd h (by assumption)
          · exact absurd h (by assumption)
          · exact absurd h (by assumption)
          · exact absurd h (by assumption)
          · scalar_tac
        · exact hprev j (by scalar_tac) hbad
    · simp only [hlt, ↓reduceIte, WP.spec_ok]
      constructor
      · intro hf; cases hf
      · rintro ⟨j, hj, hbad⟩
        exact absurd hbad (hprev j (by scalar_tac))
  · refine ⟨Nat.zero_le _, ?_⟩
    intro j hj; simp at hj

/-- Loopback security invariant (Bug #4): ANY host string containing `@`
    (userinfo injection such as `[::1]@evil.com` or `127.0.1@evil.com`), `/`,
    `\`, `?`, `#`, or whitespace/control bytes is ALWAYS rejected (`false`). -/
theorem is_loopback_rejects_userinfo_and_separators
    (bytes : Slice Std.U8) (k : Nat) (hk : k < bytes.length)
    (hbad : bytes.val[k]! = 64#u8 ∨ bytes.val[k]! = 47#u8 ∨ bytes.val[k]! = 92#u8 ∨
            bytes.val[k]! = 63#u8 ∨ bytes.val[k]! = 35#u8 ∨ bytes.val[k]!.val ≤ 32) :
    policy.is_loopback_host_bytes bytes ⦃ res => res = false ⦄ := by
  unfold policy.is_loopback_host_bytes
    CoreModels.core.slice.Slice.is_empty CoreModels.core.slice.Slice.len
    CoreModels.rust_primitives.slice.slice_length
  simp only [bind_ok]
  by_cases hempty : bytes.len = 0#usize
  · simp [hempty]
  · simp only [hempty]
    apply WP.spec_bind (has_forbidden_host_byte_spec bytes)
    intro b hb
    have htrue : b = true := hb.mpr ⟨k, hk, hbad⟩
    simp [htrue]

/-- Loopback security invariant (Bug #4): ANY bracketed host (`[...]` of length
    `> 5`, such as `[::1].evil.com`) whose 6th byte is not `:` is ALWAYS rejected. -/
theorem is_loopback_bracketed_rejects_non_colon_suffix
    (bytes : Slice Std.U8) (hlen : bytes.length > 5)
    (hopen : bytes.val[0]! = 91#u8) (hsuffix : bytes.val[5]! ≠ 58#u8) :
    policy.is_loopback_host_bytes bytes ⦃ res => res = false ⦄ := by
  unfold policy.is_loopback_host_bytes
    CoreModels.core.slice.Slice.is_empty CoreModels.core.slice.Slice.len
    CoreModels.rust_primitives.slice.slice_length
  simp only [bind_ok]
  have hne0 : bytes.len ≠ 0#usize := by
    intro hz; scalar_tac
  simp only [hne0]
  apply WP.spec_bind (has_forbidden_host_byte_spec bytes)
  intro b1 _
  by_cases hb1 : b1 = true
  · simp [hb1]
  · simp only [hb1]
    have hopen' : bytes.val[0]'(by scalar_tac) = 91#u8 := by
      rw [← list_getElem!_eq bytes.val 0 (by scalar_tac)]; exact hopen
    have hsuffix' : bytes.val[5]'(by scalar_tac) ≠ 58#u8 := by
      rw [← list_getElem!_eq bytes.val 5 (by scalar_tac)]; exact hsuffix
    step*

/-- `is_valid_ipv4_octet` is total and rejects any non-digit byte or any octet
    outside `1..=3` digits. -/
@[step]
theorem is_valid_ipv4_octet_total_and_digits
    (bytes : Slice Std.U8) (start «end» : Std.Usize) :
    policy.is_valid_ipv4_octet bytes start «end» ⦃ res =>
      res = true →
        start.val < «end».val ∧ «end».val ≤ bytes.length ∧ «end».val - start.val ≤ 3 ∧
        ∀ j, start.val ≤ j → j < «end».val →
          48 ≤ bytes.val[j]!.val ∧ bytes.val[j]!.val ≤ 57 ⦄ := by
  unfold policy.is_valid_ipv4_octet
    CoreModels.core.slice.Slice.len CoreModels.rust_primitives.slice.slice_length
  simp only [bind_ok]
  by_cases h1 : start >= «end»
  · simp [h1]
  · simp only [h1, ↓reduceIte]
    by_cases h2 : «end» > bytes.len
    · simp [h2]
    · simp only [h2, ↓reduceIte]
      have hlt_se : start.val < «end».val := by scalar_tac
      have hle_el : «end».val ≤ bytes.length := by scalar_tac
      step as ⟨i1, hi1, _⟩
      by_cases h3 : i1 > 3#usize
      · simp [h3]
      · simp only [h3, ↓reduceIte]
        have hlen3 : «end».val - start.val ≤ 3 := by scalar_tac
        unfold policy.is_valid_ipv4_octet_loop
        apply loop.spec_decr_nat
          (measure := fun st => «end».val - st.2.val)
          (inv := fun st =>
            start.val ≤ st.2.val ∧ st.2.val ≤ «end».val ∧
            st.1.val < 10 ^ (st.2.val - start.val) ∧
            ∀ j, start.val ≤ j → j < st.2.val →
              48 ≤ bytes.val[j]!.val ∧ bytes.val[j]!.val ≤ 57)
        · rintro ⟨val, i⟩ ⟨hs, he, hval_bound, hdigits⟩
          dsimp at hs he hval_bound hdigits
          unfold policy.is_valid_ipv4_octet_loop.body
          by_cases hlt : i < «end»
          · simp only [hlt, ↓reduceIte]
            have hbound_mul : val.val * 10 + 9 ≤ U32.max := by
              have hdiff : i.val - start.val ≤ 2 := by scalar_tac
              have hpow : 10 ^ (i.val - start.val) ≤ 100 := by
                have : i.val - start.val = 0 ∨ i.val - start.val = 1 ∨ i.val - start.val = 2 := by omega
                rcases this with h | h | h <;> simp [h]
              scalar_tac
            step*
            · have hdiff_next : i4.val - start.val = (i.val - start.val) + 1 := by scalar_tac
              have hval_next : value1.val < 10 ^ (i4.val - start.val) := by
                rw [hdiff_next, Nat.pow_succ]
                have : value1.val = val.val * 10 + (b.val - 48) := by scalar_tac
                have : b.val ≤ 57 := by scalar_tac
                omega
              refine ⟨by scalar_tac, by scalar_tac, hval_next, ?_, by scalar_tac⟩
              intro j hj1 hj2
              by_cases hji : j = i.val
              · subst hji
                rw [list_getElem!_eq bytes.val i.val (by scalar_tac), ← b_post1]
                constructor <;> scalar_tac
              · exact hdigits j hj1 (by scalar_tac)
          · simp only [hlt, ↓reduceIte, WP.spec_ok]
            intro _
            refine ⟨hlt_se, hle_el, hlen3, ?_⟩
            intro j hj1 hj2
            exact hdigits j hj1 (by scalar_tac)
        · refine ⟨Nat.le_refl _, Nat.le_of_lt hlt_se, by simp, ?_⟩
          intro j hj1 hj2; dsimp at hj1 hj2; omega

@[step]
private theorem is_ascii_lower_alnum_spec (c : Std.U8) :
    policy.is_ascii_lower_alnum c ⦃ res =>
      res = true → c ≠ 46#u8 ⦄ := by
  unfold policy.is_ascii_lower_alnum
  by_cases h1 : c >= 97#u8
  · by_cases h2 : c <= 122#u8
    · simp only [h1, h2, ↓reduceIte, WP.spec_ok]
      intro _ hc; subst hc; scalar_tac
    · by_cases h3 : c >= 48#u8
      · by_cases h4 : c <= 57#u8
        · simp only [h1, h2, h3, h4, ↓reduceIte, WP.spec_ok]
          intro _ hc; subst hc; scalar_tac
        · simp [h1, h2, h3, h4]
      · simp [h1, h2, h3]
  · by_cases h3 : c >= 48#u8
    · by_cases h4 : c <= 57#u8
      · simp only [h1, h3, h4, ↓reduceIte, WP.spec_ok]
        intro _ hc; subst hc; scalar_tac
      · simp [h1, h3, h4]
    · simp [h1, h3]

/-- `is_valid_handle_localpart_syntax` is total, rejects lengths outside `3..=32`,
    and guarantees that accepted localparts have no consecutive `".."` dots. -/
theorem is_valid_handle_localpart_syntax_spec (bytes : Slice Std.U8) :
    policy.is_valid_handle_localpart_syntax bytes ⦃ res =>
      res = true →
        3 ≤ bytes.length ∧ bytes.length ≤ 32 ∧
        ∀ j, 1 ≤ j → j < bytes.length →
          ¬(bytes.val[j - 1]! = 46#u8 ∧ bytes.val[j]! = 46#u8) ⦄ := by
  unfold policy.is_valid_handle_localpart_syntax
    CoreModels.core.slice.Slice.len CoreModels.rust_primitives.slice.slice_length
  simp only [bind_ok]
  by_cases hlt3 : bytes.len < 3#usize
  · simp [hlt3]
  · simp only [hlt3, ↓reduceIte]
    by_cases hgt32 : bytes.len > 32#usize
    · simp [hgt32]
    · simp only [hgt32, ↓reduceIte]
      have hlen_lo : 3 ≤ bytes.length := by scalar_tac
      have hlen_hi : bytes.length ≤ 32 := by scalar_tac
      step*
      unfold policy.is_valid_handle_localpart_syntax_loop
      apply loop.spec_decr_nat
        (measure := fun i => bytes.length - i.val)
        (inv := fun i =>
          i.val ≤ bytes.length ∧
          ∀ j, 1 ≤ j → j < i.val →
            ¬(bytes.val[j - 1]! = 46#u8 ∧ bytes.val[j]! = 46#u8))
      · intro i ⟨hle, hprev⟩
        unfold policy.is_valid_handle_localpart_syntax_loop.body
          CoreModels.core.slice.Slice.len CoreModels.rust_primitives.slice.slice_length
        simp only [bind_ok]
        by_cases hlt : i < bytes.len
        · simp only [hlt, ↓reduceIte]
          step*
          all_goals
            (refine ⟨by scalar_tac, ?_, by scalar_tac⟩;
             intro j hj1 hj2 hdots;
             by_cases hji : j = i.val
             · subst hji
               rw [list_getElem!_eq bytes.val (i.val - 1) (by scalar_tac),
                   list_getElem!_eq bytes.val i.val (by scalar_tac)] at hdots
               first
               | (simp_all; done)
               | grind
             · exact hprev j hj1 (by scalar_tac) hdots)
        · simp only [hlt, ↓reduceIte, WP.spec_ok]
          intro _
          exact ⟨hlen_lo, hlen_hi, fun j hj1 hj2 => hprev j hj1 (by scalar_tac)⟩
      · refine ⟨Nat.zero_le _, ?_⟩
        intro j hj1 hj2; simp at hj2

end RefmdInvariants.Validators
