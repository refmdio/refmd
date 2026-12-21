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

/-- Predicate for bytes permitted in a canonical server host (`[a-z0-9.-]`). -/
def IsServerHostByte (b : Std.U8) : Prop :=
  (97 ≤ b.val ∧ b.val ≤ 122) ∨ (48 ≤ b.val ∧ b.val ≤ 57) ∨ b = 45#u8 ∨ b = 46#u8

/-- Predicate for bytes permitted anywhere in a canonical server name (`[a-z0-9.:-]`). -/
def IsServerNameByte (b : Std.U8) : Prop :=
  IsServerHostByte b ∨ b = 58#u8

private theorem is_ascii_lower_alnum_iff (c : Std.U8) :
    policy.is_ascii_lower_alnum c ⦃ res =>
      res = true ↔ (97 ≤ c.val ∧ c.val ≤ 122) ∨ (48 ≤ c.val ∧ c.val ≤ 57) ⦄ := by
  unfold policy.is_ascii_lower_alnum
  by_cases h1 : c >= 97#u8
  · by_cases h2 : c <= 122#u8
    · simp only [h1, h2, ↓reduceIte, WP.spec_ok, true_iff]
      left; constructor <;> scalar_tac
    · by_cases h3 : c >= 48#u8
      · by_cases h4 : c <= 57#u8
        · simp only [h1, h2, h3, h4, ↓reduceIte, WP.spec_ok, decide_true, true_iff]
          right; constructor <;> scalar_tac
        · simp only [h1, h2, h3, h4, ↓reduceIte, WP.spec_ok, decide_false, Bool.false_eq_true, false_iff]
          rintro (⟨_, _⟩ | ⟨_, _⟩) <;> scalar_tac
      · simp only [h1, h2, h3, ↓reduceIte, WP.spec_ok, Bool.false_eq_true, false_iff]
        rintro (⟨_, _⟩ | ⟨_, _⟩) <;> scalar_tac
  · by_cases h3 : c >= 48#u8
    · by_cases h4 : c <= 57#u8
      · simp only [h1, h3, h4, ↓reduceIte, WP.spec_ok, decide_true, true_iff]
        right; constructor <;> scalar_tac
      · simp only [h1, h3, h4, ↓reduceIte, WP.spec_ok, decide_false, Bool.false_eq_true, false_iff]
        rintro (⟨_, _⟩ | ⟨_, _⟩) <;> scalar_tac
    · simp only [h1, h3, ↓reduceIte, WP.spec_ok, Bool.false_eq_true, false_iff]
      rintro (⟨_, _⟩ | ⟨_, _⟩) <;> scalar_tac

/-- `scan_colons` is total and accurately classifies zero, one, or multiple `:`
    bytes in `bytes`. -/
@[step]
theorem scan_colons_spec (bytes : Slice Std.U8) :
    policy.scan_colons bytes ⦃ res =>
      match res with
      | policy.ColonScan.None => ∀ j, j < bytes.length → bytes.val[j]! ≠ 58#u8
      | policy.ColonScan.Single pos =>
        pos.val < bytes.length ∧ bytes.val[pos.val]! = 58#u8 ∧
        ∀ j, j < bytes.length → j ≠ pos.val → bytes.val[j]! ≠ 58#u8
      | policy.ColonScan.Multiple => True ⦄ := by
  unfold policy.scan_colons policy.scan_colons_loop
  apply loop.spec_decr_nat
    (measure := fun st => bytes.length - st.2.val)
    (inv := fun st =>
      st.2.val ≤ bytes.length ∧
      match st.1 with
      | policy.ColonScan.None => ∀ j, j < st.2.val → bytes.val[j]! ≠ 58#u8
      | policy.ColonScan.Single pos =>
        pos.val < st.2.val ∧ bytes.val[pos.val]! = 58#u8 ∧
        ∀ j, j < st.2.val → j ≠ pos.val → bytes.val[j]! ≠ 58#u8
      | policy.ColonScan.Multiple => True)
  · rintro ⟨res, i⟩ ⟨hle, hinv⟩
    dsimp at hle hinv
    unfold policy.scan_colons_loop.body
      CoreModels.core.slice.Slice.len CoreModels.rust_primitives.slice.slice_length
    simp only [bind_ok]
    by_cases hlt : i < bytes.len
    · simp only [hlt, ↓reduceIte]
      step as ⟨b, _, hb⟩
      by_cases hcol : b = 58#u8
      · simp only [hcol, ↓reduceIte]
        cases res with
        | None =>
          step as ⟨i3, hi3⟩
          refine ⟨by scalar_tac, by scalar_tac, ?_, ?_, by scalar_tac⟩
          · rw [list_getElem!_eq bytes.val i.val (by scalar_tac), ← hb]; exact hcol
          · intro j hj hne
            exact hinv j (by scalar_tac)
        | Single pos =>
          simp only [WP.spec_ok]
        | Multiple =>
          simp only [WP.spec_ok]
      · simp only [hcol, ↓reduceIte]
        step as ⟨i3, hi3⟩
        refine ⟨by scalar_tac, ?_, by scalar_tac⟩
        cases res with
        | None =>
          intro j hj
          by_cases hji : j = i.val
          · subst hji
            rw [list_getElem!_eq bytes.val i.val (by scalar_tac), ← hb]; exact hcol
          · exact hinv j (by scalar_tac)
        | Single pos =>
          rcases hinv with ⟨hpos_lt, hpos_col, hother⟩
          refine ⟨by scalar_tac, hpos_col, ?_⟩
          intro j hj hne
          by_cases hji : j = i.val
          · subst hji
            rw [list_getElem!_eq bytes.val i.val (by scalar_tac), ← hb]; exact hcol
          · exact hother j (by scalar_tac) hne
        | Multiple => trivial
    · simp only [hlt, ↓reduceIte, WP.spec_ok]
      have hieq : i.val = bytes.length := by scalar_tac
      cases res with
      | None => intro j hj; exact hinv j (by omega)
      | Single pos =>
        rcases hinv with ⟨hpos_lt, hpos_col, hother⟩
        exact ⟨by omega, hpos_col, fun j hj hne => hother j (by omega) hne⟩
      | Multiple => trivial
  · refine ⟨Nat.zero_le _, ?_⟩
    intro j hj; simp at hj

/-- `is_valid_server_port_bytes` is total and guarantees that any accepted port
    has `1..=5` ASCII digits, no leading `'0'`, and all bytes in `'0'..='9'`. -/
@[step]
theorem is_valid_server_port_bytes_spec (port : Slice Std.U8) :
    policy.is_valid_server_port_bytes port ⦃ res =>
      res = true →
        1 ≤ port.length ∧ port.length ≤ 5 ∧
        port.val[0]! ≠ 48#u8 ∧
        ∀ j, j < port.length → 48 ≤ port.val[j]!.val ∧ port.val[j]!.val ≤ 57 ⦄ := by
  unfold policy.is_valid_server_port_bytes
    CoreModels.core.slice.Slice.is_empty CoreModels.core.slice.Slice.len
    CoreModels.rust_primitives.slice.slice_length
  simp only [bind_ok]
  by_cases hempty : port.len = 0#usize
  · simp [hempty]
  · simp only [hempty, decide_false, Bool.false_eq_true, ↓reduceIte]
    by_cases hgt5 : port.len > 5#usize
    · simp [hgt5]
    · simp only [hgt5, ↓reduceIte]
      have hlo : 1 ≤ port.length := by scalar_tac
      have hhi : port.length ≤ 5 := by scalar_tac
      step as ⟨b0, _, hb0⟩
      by_cases hz0 : b0 = 48#u8
      · simp [hz0]
      · simp only [hz0, ↓reduceIte]
        have hnz0 : port.val[0]! ≠ 48#u8 := by
          rw [list_getElem!_eq port.val 0 (by scalar_tac), ← hb0]; exact hz0
        unfold policy.is_valid_server_port_bytes_loop
        apply loop.spec_decr_nat
          (measure := fun st => port.length - st.2.val)
          (inv := fun st =>
            st.2.val ≤ port.length ∧
            st.1.val < 10 ^ st.2.val ∧
            ∀ j, j < st.2.val → 48 ≤ port.val[j]!.val ∧ port.val[j]!.val ≤ 57)
        · rintro ⟨val, i⟩ ⟨hle, hval_bound, hdigits⟩
          dsimp at hle hval_bound hdigits
          unfold policy.is_valid_server_port_bytes_loop.body
            CoreModels.core.slice.Slice.len CoreModels.rust_primitives.slice.slice_length
          simp only [bind_ok]
          by_cases hlt : i < port.len
          · simp only [hlt, ↓reduceIte]
            have hbound_mul : val.val * 10 + 9 ≤ U32.max := by
              have hpow : 10 ^ i.val ≤ 10000 := by
                have : i.val = 0 ∨ i.val = 1 ∨ i.val = 2 ∨ i.val = 3 ∨ i.val = 4 := by scalar_tac
                rcases this with h | h | h | h | h <;> simp [h]
              scalar_tac
            step*
            · have hval_next : value1.val < 10 ^ i5.val := by
                have hi5 : i5.val = i.val + 1 := by scalar_tac
                rw [hi5, Nat.pow_succ]
                have : value1.val = val.val * 10 + (b.val - 48) := by scalar_tac
                have : b.val ≤ 57 := by scalar_tac
                omega
              refine ⟨by scalar_tac, hval_next, ?_, by scalar_tac⟩
              intro j hj
              by_cases hji : j = i.val
              · subst hji
                rw [list_getElem!_eq port.val i.val (by scalar_tac), ← b_post1]
                constructor <;> scalar_tac
              · exact hdigits j (by scalar_tac)
          · simp only [hlt, ↓reduceIte]
            by_cases h443 : val = 443#u32
            · simp only [h443, ↓reduceIte, WP.spec_ok]
              intro _
              exact ⟨hlo, hhi, hnz0, fun j hj => hdigits j (by scalar_tac)⟩
            · simp only [h443, ↓reduceIte]
              by_cases h1024 : val >= 1024#u32
              · simp only [h1024, ↓reduceIte, WP.spec_ok]
                intro _
                exact ⟨hlo, hhi, hnz0, fun j hj => hdigits j (by scalar_tac)⟩
              · simp [h1024]
        · refine ⟨Nat.zero_le _, by simp, ?_⟩
          intro j hj; simp at hj

set_option maxHeartbeats 800000 in
/-- `is_valid_server_host_bytes` is total and guarantees that any accepted host
    has length `1..=253`, does not start or end with `.`, and contains only
    lowercase ASCII `[a-z0-9.-]`. -/
@[step]
theorem is_valid_server_host_bytes_spec (host : Slice Std.U8) :
    policy.is_valid_server_host_bytes host ⦃ res =>
      res = true →
        1 ≤ host.length ∧ host.length ≤ 253 ∧
        host.val[0]! ≠ 46#u8 ∧ host.val[host.length - 1]! ≠ 46#u8 ∧
        ∀ j, j < host.length → IsServerHostByte host.val[j]! ⦄ := by
  unfold policy.is_valid_server_host_bytes
    CoreModels.core.slice.Slice.is_empty CoreModels.core.slice.Slice.len
    CoreModels.rust_primitives.slice.slice_length
  simp only [bind_ok]
  by_cases hempty : host.len = 0#usize
  · simp [hempty]
  · simp only [hempty, decide_false, Bool.false_eq_true, ↓reduceIte]
    by_cases hgt253 : host.len > 253#usize
    · simp [hgt253]
    · simp only [hgt253, ↓reduceIte]
      have hlo : 1 ≤ host.length := by scalar_tac
      have hhi : host.length ≤ 253 := by scalar_tac
      step as ⟨b0, _, hb0⟩
      by_cases hdot0 : b0 = 46#u8
      · simp [hdot0]
      · simp only [hdot0, ↓reduceIte]
        have hndot0 : host.val[0]! ≠ 46#u8 := by
          rw [list_getElem!_eq host.val 0 (by scalar_tac), ← hb0]; exact hdot0
        step as ⟨last_idx, hlast_idx⟩
        step as ⟨blast, _, hblast⟩
        by_cases hdotlast : blast = 46#u8
        · simp [hdotlast]
        · simp only [hdotlast, ↓reduceIte]
          have hndotlast : host.val[host.length - 1]! ≠ 46#u8 := by
            have hidx_eq : last_idx.val = host.length - 1 := by scalar_tac
            rw [← hidx_eq, list_getElem!_eq host.val last_idx.val (by scalar_tac), ← hblast]
            exact hdotlast
          unfold policy.is_valid_server_host_bytes_loop
          apply loop.spec_decr_nat
            (measure := fun st => host.length - st.1.val)
            (inv := fun st =>
              st.1.val ≤ host.length ∧
              st.2.1.val ≤ 63 ∧
              st.2.2.1.val ≤ st.1.val ∧
              ∀ j, j < st.1.val → IsServerHostByte host.val[j]!)
          · rintro ⟨i, label_len, dot_count, label_all_digits, prev_was_hyphen⟩
              ⟨hle, hllen, hdots, hbytes⟩
            dsimp at hle hllen hdots hbytes
            unfold policy.is_valid_server_host_bytes_loop.body
              CoreModels.core.slice.Slice.len CoreModels.rust_primitives.slice.slice_length
            simp only [bind_ok]
            by_cases hlt : i < host.len
            · simp only [hlt, ↓reduceIte]
              step as ⟨b, _, hb⟩
              by_cases hdot : b = 46#u8
              · simp only [hdot, ↓reduceIte]
                by_cases hl0 : label_len = 0#usize
                · simp [hl0]
                · simp only [hl0, ↓reduceIte]
                  by_cases hl63 : label_len > 63#usize
                  · simp [hl63]
                  · simp only [hl63, ↓reduceIte]
                    by_cases hprev : prev_was_hyphen = true
                    · simp [hprev]
                    · simp only [hprev, Bool.false_eq_true, ↓reduceIte]
                      step as ⟨dc1, hdc1⟩
                      step as ⟨i2, hi2⟩
                      refine ⟨by scalar_tac, by decide, by scalar_tac, ?_, by scalar_tac⟩
                      intro j hj
                      by_cases hji : j = i.val
                      · subst hji
                        rw [list_getElem!_eq host.val i.val (by scalar_tac), ← hb, hdot]
                        exact Or.inr (Or.inr (Or.inr rfl))
                      · exact hbytes j (by scalar_tac)
              · simp only [hdot, ↓reduceIte]
                apply WP.spec_bind (is_ascii_lower_alnum_iff b)
                intro balnum hbalnum
                by_cases hba : balnum = true
                · simp only [hba, ↓reduceIte]
                  have hchar : IsServerHostByte b := by
                    rcases hbalnum.mp hba with h | h
                    · exact Or.inl h
                    · exact Or.inr (Or.inl h)
                  have hll_lt : label_len.val < Usize.max := by scalar_tac
                  by_cases hl0 : label_len = 0#usize
                  · simp only [hl0, ↓reduceIte]
                    by_cases hhy : b = 45#u8
                    · simp [hhy]
                    · simp only [hhy, ↓reduceIte]
                      by_cases hlt48 : b < 48#u8
                      · exfalso; rcases hbalnum.mp hba with ⟨_, _⟩ | ⟨_, _⟩ <;> scalar_tac
                      · simp only [hlt48, ↓reduceIte]
                        by_cases hgt57 : b > 57#u8
                        · simp only [hgt57, ↓reduceIte, bind_ok]
                          step as ⟨ll1, hll1⟩
                          by_cases hgt63 : ll1 > 63#usize
                          · simp [hgt63]
                          · simp only [hgt63, ↓reduceIte]
                            step as ⟨i2, hi2⟩
                            refine ⟨by scalar_tac, by scalar_tac, by scalar_tac, ?_, by scalar_tac⟩
                            intro j hj
                            by_cases hji : j = i.val
                            · subst hji; rw [list_getElem!_eq host.val i.val (by scalar_tac), ← hb]; exact hchar
                            · exact hbytes j (by scalar_tac)
                        · simp only [hgt57, ↓reduceIte, bind_ok]
                          step as ⟨ll1, hll1⟩
                          by_cases hgt63 : ll1 > 63#usize
                          · simp [hgt63]
                          · simp only [hgt63, ↓reduceIte]
                            step as ⟨i2, hi2⟩
                            refine ⟨by scalar_tac, by scalar_tac, by scalar_tac, ?_, by scalar_tac⟩
                            intro j hj
                            by_cases hji : j = i.val
                            · subst hji; rw [list_getElem!_eq host.val i.val (by scalar_tac), ← hb]; exact hchar
                            · exact hbytes j (by scalar_tac)
                  · simp only [hl0, ↓reduceIte]
                    by_cases hlt48 : b < 48#u8
                    · exfalso; rcases hbalnum.mp hba with ⟨_, _⟩ | ⟨_, _⟩ <;> scalar_tac
                    · simp only [hlt48, ↓reduceIte]
                      by_cases hgt57 : b > 57#u8
                      · simp only [hgt57, ↓reduceIte, bind_ok]
                        step as ⟨ll1, hll1⟩
                        by_cases hgt63 : ll1 > 63#usize
                        · simp [hgt63]
                        · simp only [hgt63, ↓reduceIte]
                          step as ⟨i2, hi2⟩
                          refine ⟨by scalar_tac, by scalar_tac, by scalar_tac, ?_, by scalar_tac⟩
                          intro j hj
                          by_cases hji : j = i.val
                          · subst hji; rw [list_getElem!_eq host.val i.val (by scalar_tac), ← hb]; exact hchar
                          · exact hbytes j (by scalar_tac)
                      · simp only [hgt57, ↓reduceIte, bind_ok]
                        step as ⟨ll1, hll1⟩
                        by_cases hgt63 : ll1 > 63#usize
                        · simp [hgt63]
                        · simp only [hgt63, ↓reduceIte]
                          step as ⟨i2, hi2⟩
                          refine ⟨by scalar_tac, by scalar_tac, by scalar_tac, ?_, by scalar_tac⟩
                          intro j hj
                          by_cases hji : j = i.val
                          · subst hji; rw [list_getElem!_eq host.val i.val (by scalar_tac), ← hb]; exact hchar
                          · exact hbytes j (by scalar_tac)
                · simp only [hba, Bool.false_eq_true, ↓reduceIte]
                  by_cases hhy : b = 45#u8
                  · simp only [hhy, ↓reduceIte]
                    by_cases hl0 : label_len = 0#usize
                    · simp [hl0]
                    · simp only [hl0, ↓reduceIte]
                      have hlt48 : 45#u8 < 48#u8 := by decide
                      simp only [hlt48, ↓reduceIte, bind_ok]
                      step as ⟨ll1, hll1⟩
                      by_cases hgt63 : ll1 > 63#usize
                      · simp [hgt63]
                      · simp only [hgt63, ↓reduceIte]
                        step as ⟨i2, hi2⟩
                        refine ⟨by scalar_tac, by scalar_tac, by scalar_tac, ?_, by scalar_tac⟩
                        intro j hj
                        by_cases hji : j = i.val
                        · subst hji
                          rw [list_getElem!_eq host.val i.val (by scalar_tac), ← hb, hhy]
                          exact Or.inr (Or.inr (Or.inl rfl))
                        · exact hbytes j (by scalar_tac)
                  · simp [hhy]
            · simp only [hlt, ↓reduceIte]
              have hieq : i.val = host.length := by scalar_tac
              by_cases hdc : dot_count >= 1#usize
              · simp only [hdc, ↓reduceIte]
                by_cases hll1 : label_len >= 1#usize
                · simp only [hll1, ↓reduceIte]
                  by_cases hll63 : label_len <= 63#usize
                  · simp only [hll63, ↓reduceIte]
                    by_cases hprev : prev_was_hyphen = true
                    · simp only [hprev, ↓reduceIte, WP.spec_ok]; intro hf; cases hf
                    · simp only [hprev, Bool.false_eq_true, ↓reduceIte, WP.spec_ok]
                      intro _
                      exact ⟨hlo, hhi, hndot0, hndotlast, fun j hj => hbytes j (by omega)⟩
                  · simp only [hll63, ↓reduceIte, WP.spec_ok]; intro hf; cases hf
                · simp only [hll1, ↓reduceIte, WP.spec_ok]; intro hf; cases hf
              · simp only [hdc, ↓reduceIte, WP.spec_ok]; intro hf; cases hf
          · refine ⟨Nat.zero_le _, by decide, by decide, ?_⟩
            intro j hj; simp at hj

/-- `is_valid_server_name_bytes` is total and guarantees that any accepted
    server name has length `1..=255`, contains only `[a-z0-9.:-]`, and if a `:`
    port separator is present at `pos`, the suffix `bytes[pos+1..]` is a valid
    1..=5 digit port with no leading `'0'`. -/
theorem is_valid_server_name_bytes_spec (bytes : Slice Std.U8) :
    policy.is_valid_server_name_bytes bytes ⦃ res =>
      res = true →
        1 ≤ bytes.length ∧ bytes.length ≤ 255 ∧
        (∀ j, j < bytes.length → IsServerNameByte bytes.val[j]!) ∧
        (∀ pos, pos < bytes.length → bytes.val[pos]! = 58#u8 →
          1 ≤ bytes.length - (pos + 1) ∧ bytes.length - (pos + 1) ≤ 5 ∧
          bytes.val[pos + 1]! ≠ 48#u8 ∧
          ∀ j, pos + 1 ≤ j → j < bytes.length →
            48 ≤ bytes.val[j]!.val ∧ bytes.val[j]!.val ≤ 57) ⦄ := by
  unfold policy.is_valid_server_name_bytes
    CoreModels.core.slice.Slice.is_empty CoreModels.core.slice.Slice.len
    CoreModels.rust_primitives.slice.slice_length
  simp only [bind_ok]
  by_cases hempty : bytes.len = 0#usize
  · simp [hempty]
  · simp only [hempty, decide_false, Bool.false_eq_true, ↓reduceIte]
    by_cases hgt255 : bytes.len > 255#usize
    · simp [hgt255]
    · simp only [hgt255, ↓reduceIte]
      have hlo : 1 ≤ bytes.length := by scalar_tac
      have hhi : bytes.length ≤ 255 := by scalar_tac
      apply WP.spec_bind (scan_colons_spec bytes)
      intro cs hcs
      cases cs with
      | None =>
        apply WP.spec_mono (is_valid_server_host_bytes_spec bytes)
        intro res hres htrue
        rcases hres htrue with ⟨_, _, _, _, hbytes⟩
        refine ⟨hlo, hhi, fun j hj => Or.inl (hbytes j hj), ?_⟩
        intro pos hpos hcol
        exact absurd hcol (hcs pos hpos)
      | Multiple =>
        simp only [WP.spec_ok]
        intro hf; cases hf
      | Single pos =>
        rcases hcs with ⟨hpos_lt, hpos_col, hother⟩
        step as ⟨i1, hi1⟩
        unfold CoreModels.core.Slice.Insts.CoreOpsIndexIndex.index
          CoreModels.core.ops.range.RangeFromUsize.Insts.CoreSliceIndexSliceIndexSliceSlice
          CoreModels.core.ops.range.RangeFromUsize.Insts.CoreSliceIndexSliceIndexSliceSlice.get
          CoreModels.rust_primitives.slice.slice_length
        simp only [bind_ok]
        have hi1_le : i1 <= bytes.len := by scalar_tac
        simp only [hi1_le, ↓reduceIte]
        unfold CoreModels.rust_primitives.slice.slice_slice
        step as ⟨port_slice, _, _, _, hport_len, hport_get⟩
        apply WP.spec_bind (is_valid_server_port_bytes_spec port_slice)
        intro bport hbport
        by_cases hbp : bport = true
        · simp only [hbp, ↓reduceIte]
          rcases hbport hbp with ⟨hp_lo, hp_hi, hp_nz0, hp_digits⟩
          unfold CoreModels.core.ops.range.RangeToUsize.Insts.CoreSliceIndexSliceIndexSliceSlice.get
            CoreModels.rust_primitives.slice.slice_length
          simp only [bind_ok]
          have hpos_le : pos <= bytes.len := by scalar_tac
          simp only [hpos_le, ↓reduceIte]
          unfold CoreModels.rust_primitives.slice.slice_slice
          step as ⟨host_slice, _, _, _, _, hhost_get⟩
          apply WP.spec_mono (is_valid_server_host_bytes_spec host_slice)
          intro res hres htrue
          rcases hres htrue with ⟨_, _, _, _, hh_bytes⟩
          have hport_elem : ∀ k, k < port_slice.length →
              port_slice.val[k]! = bytes.val[pos.val + 1 + k]! := by
            intro k hk
            rw [list_getElem!_eq port_slice.val k hk,
                list_getElem!_eq bytes.val (pos.val + 1 + k) (by scalar_tac)]
            have hg := hport_get k (by scalar_tac)
            change port_slice[k]'(by scalar_tac) = bytes[pos.val + 1 + k]'(by scalar_tac)
            simpa [hi1] using hg
          have hhost_elem : ∀ k, k < host_slice.length →
              host_slice.val[k]! = bytes.val[k]! := by
            intro k hk
            rw [list_getElem!_eq host_slice.val k hk,
                list_getElem!_eq bytes.val k (by scalar_tac)]
            have hg := hhost_get k (by scalar_tac)
            change host_slice[k]'(by scalar_tac) = bytes[k]'(by scalar_tac)
            simpa using hg
          refine ⟨hlo, hhi, ?_, ?_⟩
          · intro j hj
            by_cases hjlt : j < pos.val
            · have hh := hh_bytes j (by scalar_tac)
              rw [hhost_elem j (by scalar_tac)] at hh
              exact Or.inl hh
            · by_cases hjeq : j = pos.val
              · subst hjeq; exact Or.inr hpos_col
              · have hpd := hp_digits (j - (pos.val + 1)) (by scalar_tac)
                rw [hport_elem (j - (pos.val + 1)) (by scalar_tac)] at hpd
                have hidx : pos.val + 1 + (j - (pos.val + 1)) = j := by omega
                rw [hidx] at hpd
                exact Or.inl (Or.inr (Or.inl hpd))
          · intro p hp hcol
            have hpeq : p = pos.val := by
              by_contra hne
              exact hother p hp hne hcol
            subst hpeq
            refine ⟨by scalar_tac, by scalar_tac, ?_, ?_⟩
            · have h0 := hport_elem 0 (by scalar_tac)
              simpa [h0] using hp_nz0
            · intro j hj1 hj2
              have hpd := hp_digits (j - (pos.val + 1)) (by scalar_tac)
              rw [hport_elem (j - (pos.val + 1)) (by scalar_tac)] at hpd
              have hidx : pos.val + 1 + (j - (pos.val + 1)) = j := by omega
              rwa [hidx] at hpd
        · simp [hbp]

/-- Server name validator rejects empty inputs. -/
theorem is_valid_server_name_rejects_empty (bytes : Slice Std.U8)
    (hempty : bytes.length = 0) :
    policy.is_valid_server_name_bytes bytes ⦃ res => res = false ⦄ := by
  apply WP.spec_mono (is_valid_server_name_bytes_spec bytes)
  intro res hres
  cases res with
  | false => rfl
  | true =>
    rcases hres rfl with ⟨hlo, _, _, _⟩
    omega

/-- Server name validator rejects inputs longer than `MAX_SERVER_NAME` (255 bytes). -/
theorem is_valid_server_name_rejects_overlong (bytes : Slice Std.U8)
    (hlong : bytes.length > 255) :
    policy.is_valid_server_name_bytes bytes ⦃ res => res = false ⦄ := by
  apply WP.spec_mono (is_valid_server_name_bytes_spec bytes)
  intro res hres
  cases res with
  | false => rfl
  | true =>
    rcases hres rfl with ⟨_, hhi, _, _⟩
    omega

/-- Server name validator rejects any byte that is whitespace/control (`≤ 32`),
    uppercase ASCII (`A..=Z`), userinfo (`@`), path/query/fragment (`/`, `\`,
    `?`, `#`), or bracket (`[`, `]`). -/
theorem is_valid_server_name_rejects_forbidden_chars
    (bytes : Slice Std.U8) (k : Nat) (hk : k < bytes.length)
    (hbad : bytes.val[k]!.val ≤ 32 ∨
            (65 ≤ bytes.val[k]!.val ∧ bytes.val[k]!.val ≤ 90) ∨
            bytes.val[k]! = 64#u8 ∨ bytes.val[k]! = 47#u8 ∨ bytes.val[k]! = 92#u8 ∨
            bytes.val[k]! = 63#u8 ∨ bytes.val[k]! = 35#u8 ∨
            bytes.val[k]! = 91#u8 ∨ bytes.val[k]! = 93#u8) :
    policy.is_valid_server_name_bytes bytes ⦃ res => res = false ⦄ := by
  apply WP.spec_mono (is_valid_server_name_bytes_spec bytes)
  intro res hres
  cases res with
  | false => rfl
  | true =>
    rcases hres rfl with ⟨_, _, hbytes, _⟩
    have hok := hbytes k hk
    have hv_ok : (97 ≤ bytes.val[k]!.val ∧ bytes.val[k]!.val ≤ 122) ∨
        (48 ≤ bytes.val[k]!.val ∧ bytes.val[k]!.val ≤ 57) ∨
        bytes.val[k]!.val = 45 ∨ bytes.val[k]!.val = 46 ∨ bytes.val[k]!.val = 58 := by
      rcases hok with ((h | h | h | h) | h)
      · exact Or.inl h
      · exact Or.inr (Or.inl h)
      · exact Or.inr (Or.inr (Or.inl (by rw [h]; rfl)))
      · exact Or.inr (Or.inr (Or.inr (Or.inl (by rw [h]; rfl))))
      · exact Or.inr (Or.inr (Or.inr (Or.inr (by rw [h]; rfl))))
    have hv_bad : bytes.val[k]!.val ≤ 32 ∨
        (65 ≤ bytes.val[k]!.val ∧ bytes.val[k]!.val ≤ 90) ∨
        bytes.val[k]!.val = 64 ∨ bytes.val[k]!.val = 47 ∨ bytes.val[k]!.val = 92 ∨
        bytes.val[k]!.val = 63 ∨ bytes.val[k]!.val = 35 ∨
        bytes.val[k]!.val = 91 ∨ bytes.val[k]!.val = 93 := by
      rcases hbad with h | h | h | h | h | h | h | h | h
      · exact Or.inl h
      · exact Or.inr (Or.inl h)
      · exact Or.inr (Or.inr (Or.inl (by rw [h]; rfl)))
      · exact Or.inr (Or.inr (Or.inr (Or.inl (by rw [h]; rfl))))
      · exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inl (by rw [h]; rfl)))))
      · exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inl (by rw [h]; rfl))))))
      · exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inl (by rw [h]; rfl)))))))
      · exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inl (by rw [h]; rfl))))))))
      · exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (by rw [h]; rfl))))))))
    omega

end RefmdInvariants.Validators
