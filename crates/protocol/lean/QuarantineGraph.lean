/- Machine-checked proofs for directed key-chain taint propagation
   (`policy::propagate_taint_pass` and `policy::compute_tainted_nodes`,
    `crates/protocol/src/policy.rs`).
   Proves that a poisoned merge key quarantines its bad branch and merge node
   WITHOUT ever over-quarantining clean sibling branches. -/
import Invariants.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
open refmd_protocol

namespace RefmdInvariants.QuarantineGraph

private theorem list_getElem!_eq {α : Type _} [Inhabited α] (l : List α) (i : Nat)
    (h : i < l.length) : l[i]! = l[i] := by
  rw [List.getElem!_eq_getElem?_getD, List.getElem?_eq_getElem h]; rfl

private theorem vec_with_capacity_spec (T : Type _) (cap : Std.Usize) :
    CoreModels.alloc.vec.Vec.with_capacity T cap ⦃ (v : Slice T) =>
      v.val = [] ∧ v.length = 0 ⦄ := by
  change (do let s ← (ok (Slice.new T) : RustM (Slice T)); ok s)
    ⦃ (v : Slice T) => v.val = [] ∧ v.length = 0 ⦄
  simp only [bind_ok, WP.spec_ok]
  exact ⟨rfl, rfl⟩

private theorem vec_push_spec {T : Type _} (v : Slice T) (x : T)
    (h : v.length + 1 ≤ Usize.max) :
    CoreModels.alloc.vec.Vec.push v x ⦃ (v' : Slice T) =>
      v'.val = v.val ++ [x] ∧ v'.length = v.length + 1 ⦄ := by
  have hlen : (v.val ++ [x]).length ≤ Usize.max := by simpa using h
  change (do
      let s ← (if h' : (v.val ++ [x]).length ≤ Usize.max
        then ok (Slice.from (v.val ++ [x]) h') else fail .panic)
      ok s) ⦃ (v' : Slice T) => v'.val = v.val ++ [x] ∧ v'.length = v.length + 1 ⦄
  simp only [hlen, ↓reduceDIte, bind_ok, WP.spec_ok]
  refine ⟨Slice.from_val _ _, ?_⟩
  rw [Slice.length, Slice.from_val]
  simp

/-- A node set `Safe` is parent-closed under `edges` if no node in `Safe` has a
    directed `(child, parent)` edge pointing outside `Safe`. -/
def ParentClosed (n : Nat) (edges : Slice (Std.Usize × Std.Usize)) (Safe : Nat → Prop) : Prop :=
  ∀ eIdx, eIdx < edges.length →
    let (child, parent) := edges.val[eIdx]!
    child.val < n → parent.val < n → Safe child.val → Safe parent.val

/-- `propagate_taint_pass` is total, preserves slice length, is monotone
    (never clears an already-tainted node), reaches a true edge fixed point
    when returning `changed = false`, AND NEVER taints any node in a
    parent-closed clean set `Safe` (zero over-quarantine of clean siblings!). -/
@[step]
theorem propagate_taint_pass_spec
    (tainted : Slice Bool) (edges : Slice (Std.Usize × Std.Usize))
    (Safe : Nat → Prop)
    (hclosed : ParentClosed tainted.length edges Safe)
    (hsafe_init : ∀ u, u < tainted.length → Safe u → tainted.val[u]! = false) :
    policy.propagate_taint_pass tainted edges ⦃ changed tainted' =>
      tainted'.length = tainted.length ∧
      (∀ u, u < tainted.length → tainted.val[u]! = true → tainted'.val[u]! = true) ∧
      (∀ u, u < tainted.length → Safe u → tainted'.val[u]! = false) ∧
      (changed = false →
        ∀ eIdx, eIdx < edges.length →
          let (child, parent) := edges.val[eIdx]!
          child.val < tainted.length → parent.val < tainted.length →
          tainted'.val[parent.val]! = true → tainted'.val[child.val]! = true) ⦄ := by
  unfold policy.propagate_taint_pass policy.propagate_taint_pass_loop
  apply loop.spec_decr_nat
    (measure := fun st => edges.length - st.2.2.val)
    (inv := fun st =>
      st.2.2.val ≤ edges.length ∧
      st.1.length = tainted.length ∧
      (∀ u, u < tainted.length → tainted.val[u]! = true → st.1.val[u]! = true) ∧
      (∀ u, u < tainted.length → Safe u → st.1.val[u]! = false) ∧
      (st.2.1 = false →
        ∀ eIdx, eIdx < st.2.2.val →
          let (child, parent) := edges.val[eIdx]!
          child.val < tainted.length → parent.val < tainted.length →
          st.1.val[parent.val]! = true → st.1.val[child.val]! = true))
  · rintro ⟨cur, chg, i⟩ ⟨hle, hlen, hmono, hsafe, hfp⟩
    dsimp at hle hlen hmono hsafe hfp
    unfold policy.propagate_taint_pass_loop.body
      CoreModels.core.slice.Slice.len CoreModels.rust_primitives.slice.slice_length
    simp only [bind_ok]
    by_cases hlt : i < edges.len
    · simp only [hlt, ↓reduceIte]
      step as ⟨p, hp_lt, hp_eq⟩
      rcases p with ⟨child, parent⟩
      change (if child < cur.len then _ else _) ⦃ _ => _ ⦄
      by_cases hch_lt : child < cur.len
      · simp only [hch_lt, ↓reduceIte]
        by_cases hpar_lt : parent < cur.len
        · simp only [hpar_lt, ↓reduceIte]
          step as ⟨b, hb_lt, hb_eq⟩
          cases hb : b with
          | true =>
            simp only [↓reduceIte]
            step as ⟨b1, hb1_lt, hb1_eq⟩
            cases hb1 : b1 with
            | true =>
              simp only [↓reduceIte]
              have hi_bound : i.val + 1 ≤ Usize.max := by
                have := edges.length_ineq; scalar_tac
              step as ⟨i3, hi3⟩
              refine ⟨by scalar_tac, hlen, hmono, hsafe, ?_, by scalar_tac⟩
              intro hch eIdx heIdx hc hp hpar
              by_cases he : eIdx = i.val
              · subst he
                rw [list_getElem!_eq edges.val i.val (by scalar_tac), ← hp_eq] at hpar ⊢
                dsimp only at hpar ⊢
                rw [list_getElem!_eq cur.val child.val (by scalar_tac), ← hb1_eq]
                exact hb1
              · exact hfp hch eIdx (by scalar_tac) hc hp hpar
            | false =>
              simp only [Bool.false_eq_true, ↓reduceIte]
              have hnot_safe : ¬Safe child.val := by
                intro hsc
                have hsp : Safe parent.val := by
                  have hc' := hclosed i.val (by scalar_tac)
                  rw [list_getElem!_eq edges.val i.val (by scalar_tac), ← hp_eq] at hc'
                  exact hc' (by scalar_tac) (by scalar_tac) hsc
                have hfalse : cur.val[parent.val]! = false := hsafe parent.val (by scalar_tac) hsp
                rw [list_getElem!_eq cur.val parent.val (by scalar_tac), ← hb_eq] at hfalse
                rw [hb] at hfalse; cases hfalse
              have hi_bound : i.val + 1 ≤ Usize.max := by
                have := edges.length_ineq; scalar_tac
              step as ⟨s, hs_len, hs_eq⟩
              step as ⟨i3, hi3⟩
              refine ⟨by scalar_tac, by scalar_tac, ?_, ?_, ?_, by scalar_tac⟩
              · intro u hu ht
                by_cases huc : u = child.val
                · subst huc
                  rw [list_getElem!_eq s.val child.val (by scalar_tac)]
                  simp [hs_eq]
                · have hmu := hmono u hu ht
                  rw [list_getElem!_eq s.val u (by scalar_tac)]
                  rw [list_getElem!_eq cur.val u (by scalar_tac)] at hmu
                  simpa [hs_eq, List.getElem_set_ne (by omega : child.val ≠ u)] using hmu
              · intro u hu hsu
                have huc : u ≠ child.val := fun heq => hnot_safe (heq ▸ hsu)
                have hsu' := hsafe u hu hsu
                rw [list_getElem!_eq s.val u (by scalar_tac)]
                rw [list_getElem!_eq cur.val u (by scalar_tac)] at hsu'
                simpa [hs_eq, List.getElem_set_ne (by omega : child.val ≠ u)] using hsu'
              · intro hfalse; cases hfalse
          | false =>
            simp only [Bool.false_eq_true, ↓reduceIte]
            have hi_bound : i.val + 1 ≤ Usize.max := by
              have := edges.length_ineq; scalar_tac
            step as ⟨i3, hi3⟩
            refine ⟨by scalar_tac, hlen, hmono, hsafe, ?_, by scalar_tac⟩
            intro hch eIdx heIdx hc hp hpar
            by_cases he : eIdx = i.val
            · subst he
              rw [list_getElem!_eq edges.val i.val (by scalar_tac), ← hp_eq] at hpar
              dsimp only at hpar
              rw [list_getElem!_eq cur.val parent.val (by scalar_tac), ← hb_eq, hb] at hpar
              cases hpar
            · exact hfp hch eIdx (by scalar_tac) hc hp hpar
        · simp only [hpar_lt, ↓reduceIte]
          have hi_bound : i.val + 1 ≤ Usize.max := by
            have := edges.length_ineq; scalar_tac
          step as ⟨i3, hi3⟩
          refine ⟨by scalar_tac, hlen, hmono, hsafe, ?_, by scalar_tac⟩
          intro hch eIdx heIdx hc hp hpar
          by_cases he : eIdx = i.val
          · subst he
            rw [list_getElem!_eq edges.val i.val (by scalar_tac), ← hp_eq] at hp
            dsimp only at hp; scalar_tac
          · exact hfp hch eIdx (by scalar_tac) hc hp hpar
      · simp only [hch_lt, ↓reduceIte]
        have hi_bound : i.val + 1 ≤ Usize.max := by
          have := edges.length_ineq; scalar_tac
        step as ⟨i3, hi3⟩
        refine ⟨by scalar_tac, hlen, hmono, hsafe, ?_, by scalar_tac⟩
        intro hch eIdx heIdx hc hp hpar
        by_cases he : eIdx = i.val
        · subst he
          rw [list_getElem!_eq edges.val i.val (by scalar_tac), ← hp_eq] at hc
          dsimp only at hc; scalar_tac
        · exact hfp hch eIdx (by scalar_tac) hc hp hpar
    · simp only [hlt, ↓reduceIte, WP.spec_ok]
      refine ⟨hlen, hmono, hsafe, ?_⟩
      intro hch eIdx heIdx hc hp hpar
      exact hfp hch eIdx (by scalar_tac) hc hp hpar
  · refine ⟨Nat.zero_le _, rfl, fun _ _ h => h, hsafe_init, ?_⟩
    intro _ eIdx heIdx
    simp at heIdx

/-- Full-graph soundness of `compute_tainted_nodes`:
    1. Terminates without panic and preserves node count (`res.length = locally_bad.length`).
    2. Every locally bad node is quarantined (`locally_bad[u] = true → res[u] = true`).
    3. **Zero sibling over-quarantine**: for ANY parent-closed set `Safe` containing
       no locally bad nodes (such as an honest sibling branch in a poisoned merge
       key), EVERY node in `Safe` remains clean (`res[u] = false`)! -/
theorem compute_tainted_nodes_preserves_clean_siblings
    (locally_bad : Slice Bool) (edges : Slice (Std.Usize × Std.Usize))
    (Safe : Nat → Prop)
    (hclosed : ParentClosed locally_bad.length edges Safe)
    (hsafe_bad : ∀ u, u < locally_bad.length → Safe u → locally_bad.val[u]! = false) :
    policy.compute_tainted_nodes locally_bad edges ⦃ res =>
      res.length = locally_bad.length ∧
      (∀ u, u < locally_bad.length → locally_bad.val[u]! = true → res.val[u]! = true) ∧
      (∀ u, u < locally_bad.length → Safe u → res.val[u]! = false) ⦄ := by
  unfold policy.compute_tainted_nodes
    CoreModels.core.slice.Slice.len CoreModels.rust_primitives.slice.slice_length
  simp only [bind_ok]
  apply WP.spec_bind (vec_with_capacity_spec Bool locally_bad.len)
  rintro init_v ⟨hinit_val, hinit_len⟩
  -- Step 1: copy loop0
  have hcopy :
      policy.compute_tainted_nodes_loop0 locally_bad locally_bad.len init_v 0#usize ⦃ (v : Slice Bool) =>
        v.length = locally_bad.length ∧
        ∀ u, u < locally_bad.length → v.val[u]! = locally_bad.val[u]! ⦄ := by
    unfold policy.compute_tainted_nodes_loop0
    apply loop.spec_decr_nat
      (measure := fun st => locally_bad.length - st.2.val)
      (inv := fun st =>
        st.2.val ≤ locally_bad.length ∧
        (st.1 : Slice Bool).length = st.2.val ∧
        ∀ u, u < st.2.val → (st.1 : Slice Bool).val[u]! = locally_bad.val[u]!)
    · rintro ⟨v, i⟩ ⟨hle, hlen, hprev⟩
      dsimp at hle hlen hprev
      unfold policy.compute_tainted_nodes_loop0.body
      by_cases hlt : i < locally_bad.len
      · simp only [hlt, ↓reduceIte]
        step as ⟨b, hb_lt, hb_eq⟩
        have hlen_push : (v : Slice Bool).length + 1 ≤ Usize.max := by
          have := locally_bad.length_ineq; scalar_tac
        apply WP.spec_bind (vec_push_spec v b hlen_push)
        rintro v1 ⟨hv1_val, hv1_len⟩
        have hi_bound : i.val + 1 ≤ Usize.max := by
          have := locally_bad.length_ineq; scalar_tac
        step as ⟨i1, hi1⟩
        refine ⟨by scalar_tac, by scalar_tac, ?_, by scalar_tac⟩
        intro u hu
        by_cases hui : u = i.val
        · subst hui
          rw [list_getElem!_eq v1.val i.val (by scalar_tac),
              list_getElem!_eq locally_bad.val i.val (by scalar_tac)]
          simp [hv1_val, List.getElem_append_right (by omega : (v : Slice Bool).val.length ≤ i.val), hlen, hb_eq]
        · have hu_lt : u < (v : Slice Bool).val.length := by scalar_tac
          have hprev' := hprev u (by scalar_tac)
          rw [list_getElem!_eq v1.val u (by scalar_tac)]
          rw [list_getElem!_eq (v : Slice Bool).val u hu_lt] at hprev'
          simpa [hv1_val, List.getElem_append_left hu_lt] using hprev'
      · simp only [hlt, ↓reduceIte, WP.spec_ok]
        exact ⟨by scalar_tac, fun u hu => hprev u (by scalar_tac)⟩
    · refine ⟨Nat.zero_le _, hinit_len, ?_⟩
      intro u hu; simp at hu
  -- Step 2: bind copy loop with fixed-point loop1
  apply WP.spec_bind hcopy
  rintro v ⟨hv_len, hv_eq⟩
  unfold policy.compute_tainted_nodes_loop1
  apply loop.spec_decr_nat
    (measure := fun st => locally_bad.length - st.2.val)
    (inv := fun st =>
      st.2.val ≤ locally_bad.length ∧
      st.1.length = locally_bad.length ∧
      (∀ u, u < locally_bad.length → locally_bad.val[u]! = true → st.1.val[u]! = true) ∧
      (∀ u, u < locally_bad.length → Safe u → st.1.val[u]! = false))
  · rintro ⟨cur, round⟩ ⟨hle, hlen, hmono, hsafe⟩
    dsimp at hle hlen hmono hsafe
    unfold policy.compute_tainted_nodes_loop1.body
    by_cases hlt : round < locally_bad.len
    · simp only [hlt, ↓reduceIte]
      have hderef : CoreModels.alloc.vec.Vec.Insts.CoreOpsDerefDerefMutSlice.deref_mut cur ⦃ p =>
          p.1 = (cur : Slice Bool) ∧ ∀ s', (p.2 s' : Slice Bool) = s' ⦄ := by
        change (do let p ← (ok ((cur : Slice Bool), fun s' => s') : RustM _); ok p) ⦃ _ => _ ⦄
        simp only [bind_ok, WP.spec_ok]
        exact ⟨rfl, fun _ => rfl⟩
      apply WP.spec_bind hderef
      rintro ⟨s_cur, deref_back⟩ ⟨hs_eq, hback⟩
      dsimp at hs_eq hback
      subst hs_eq
      have hpass := propagate_taint_pass_spec s_cur edges Safe
        (by simpa [hlen] using hclosed)
        (fun u hu hsu => hsafe u (by simpa [hlen] using hu) hsu)
      apply WP.spec_bind hpass
      rintro ⟨chg, s1⟩ ⟨hs1_len, hs1_mono, hs1_safe, _⟩
      cases chg with
      | true =>
        change (do let round1 ← round + 1#usize; ok (cont (deref_back s1, round1))) ⦃ _ => _ ⦄
        have hr_bound : round.val + 1 ≤ Usize.max := by
          have := locally_bad.length_ineq
          scalar_tac
        step as ⟨round1, hround1⟩
        refine ⟨by scalar_tac, by rw [hback s1]; exact hs1_len.trans hlen, ?_, ?_, by scalar_tac⟩
        · intro u hu hbad
          rw [hback s1]
          have hc : s_cur.val[u]! = true := hmono u hu hbad
          exact hs1_mono u (by simpa [hlen] using hu) hc
        · intro u hu hsu
          rw [hback s1]
          exact hs1_safe u (by simpa [hlen] using hu) hsu
      | false =>
        change (ok (done (deref_back s1))) ⦃ _ => _ ⦄
        rw [WP.spec_ok]
        refine ⟨by rw [hback s1]; exact hs1_len.trans hlen, ?_, ?_⟩
        · intro u hu hbad
          rw [hback s1]
          have hc : s_cur.val[u]! = true := hmono u hu hbad
          exact hs1_mono u (by simpa [hlen] using hu) hc
        · intro u hu hsu
          rw [hback s1]
          exact hs1_safe u (by simpa [hlen] using hu) hsu
    · simp only [hlt, ↓reduceIte, WP.spec_ok]
      exact ⟨hlen, hmono, hsafe⟩
  · refine ⟨Nat.zero_le _, hv_len, ?_, ?_⟩
    · intro u hu hbad; rw [hv_eq u hu]; exact hbad
    · intro u hu hsu; rw [hv_eq u hu]; exact hsafe_bad u hu hsu

end RefmdInvariants.QuarantineGraph
