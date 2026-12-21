/- Machine-checked proofs for DAG state-resolution RBAC, PowerTier, LWW slot
   protection, and C5 universal key dominance (`crates/protocol/src/policy.rs`). -/
import Invariants.Extraction
import Invariants.Verification.Permissions
import Invariants.Verification.MerkleAndOrdering

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
open refmd_protocol

namespace RefmdInvariants.StateResolution

/-- `PowerTier` hierarchy:
    Creator-Owner (4) > Co-Owner (3) > Sub-Admin (2) > Regular Member (1) > Non-Member (0). -/
theorem power_tier_ranks_non_member
    (is_owner is_creator : Bool) (perms : authorization.permission.Permissions) :
    policy.compute_power_tier false is_owner is_creator perms =
      ok { rank := 0#u8, perm_count := 0#u8 } := by
  unfold policy.compute_power_tier
  rfl

theorem power_tier_creator_owner (perms : authorization.permission.Permissions) :
    policy.compute_power_tier true true true perms =
      ok { rank := 4#u8, perm_count := 16#u8 } := by
  unfold policy.compute_power_tier
  rfl

theorem power_tier_co_owner (perms : authorization.permission.Permissions) :
    policy.compute_power_tier true true false perms =
      ok { rank := 3#u8, perm_count := 16#u8 } := by
  unfold policy.compute_power_tier
  rfl

/-- `power_tier_ge` is reflexive. -/
theorem power_tier_ge_refl (t : policy.PowerTier) :
    policy.power_tier_ge t t = ok true := by
  unfold policy.power_tier_ge
  simp

/-- `power_tier_ge` is transitive. -/
theorem power_tier_ge_trans (a b c : policy.PowerTier)
    (hab : policy.power_tier_ge a b = ok true)
    (hbc : policy.power_tier_ge b c = ok true) :
    policy.power_tier_ge a c = ok true := by
  unfold policy.power_tier_ge at hab hbc ⊢
  by_cases h1 : a.rank > b.rank
  · by_cases h2 : b.rank > c.rank
    · have h3 : a.rank > c.rank := by
        have : a.rank.val > b.rank.val := h1
        have : b.rank.val > c.rank.val := h2
        show a.rank.val > c.rank.val; omega
      simp [h3]
    · by_cases h2e : b.rank = c.rank
      · have h3 : a.rank > c.rank := by
          have : a.rank.val > b.rank.val := h1
          have : b.rank.val = c.rank.val := congrArg UScalar.val h2e
          show a.rank.val > c.rank.val; omega
        simp [h3]
      · simp [h2, h2e] at hbc
  · by_cases h1e : a.rank = b.rank
    · simp [h1e] at hab
      by_cases h2 : b.rank > c.rank
      · have h3 : a.rank > c.rank := by
          have : a.rank.val = b.rank.val := congrArg UScalar.val h1e
          have : b.rank.val > c.rank.val := h2
          show a.rank.val > c.rank.val; omega
        simp [h3]
      · by_cases h2e : b.rank = c.rank
        · simp [h2e] at hbc
          have h3e : a.rank = c.rank := h1e.trans h2e
          have h3p : a.perm_count >= c.perm_count := by
            have : a.perm_count.val ≥ b.perm_count.val := hab
            have : b.perm_count.val ≥ c.perm_count.val := hbc
            show a.perm_count.val ≥ c.perm_count.val; omega
          simp [h3e, h3p]
        · simp [h2, h2e] at hbc
    · simp [h1, h1e] at hab

/-- LWW slot protection: a concurrent lower-tier writer (strictly lower rank)
    can NEVER overwrite a slot written by a higher-tier writer. -/
theorem lww_blocks_concurrent_lower_tier
    (existing writer : policy.PowerTier)
    (hlower : writer.rank < existing.rank) :
    policy.lww_slot_allowed (core.option.Option.Some existing) writer false = ok false := by
  unfold policy.lww_slot_allowed policy.power_tier_ge
  have hng : ¬(writer.rank > existing.rank) := by
    have : writer.rank.val < existing.rank.val := hlower
    show ¬(writer.rank.val > existing.rank.val); omega
  have hne : writer.rank ≠ existing.rank := by
    intro heq
    have : writer.rank.val < existing.rank.val := hlower
    have : writer.rank.val = existing.rank.val := congrArg UScalar.val heq
    omega
  simp [hng, hne]

/-- LWW causal progress: a causally newer writer (whose ancestors include the
    previous slot writer) is always allowed to update the slot. -/
theorem lww_allows_causal_descendant
    (existing writer : policy.PowerTier) :
    policy.lww_slot_allowed (core.option.Option.Some existing) writer true = ok true := by
  unfold policy.lww_slot_allowed
  rfl

/-- RBAC Rule 1: a non-owner can NEVER assign `OWNER_ROLE`, regardless of their
    permission bitmask. -/
theorem non_owner_cannot_assign_owner_role
    (actor_perms : authorization.permission.Permissions)
    (target_role_perms : core.option.Option authorization.permission.Permissions) :
    policy.can_assign_role_decision false actor_perms true target_role_perms = ok false := by
  unfold policy.can_assign_role_decision
  rfl

/-- RBAC Rule 2: assigning an undefined non-owner role is always rejected. -/
theorem cannot_assign_unknown_role
    (actor_is_owner : Bool) (actor_perms : authorization.permission.Permissions) :
    policy.can_assign_role_decision actor_is_owner actor_perms false core.option.Option.None =
      ok false := by
  unfold policy.can_assign_role_decision
  rfl

/-- RBAC non-escalation for `ChangeRole`: if `can_change_role_decision` accepts,
    then the actor holds `ManageRoles`, includes every permission the role had
    before, AND includes every permission the role has after (cannot grant a
    permission the actor lacks). -/
theorem change_role_no_privilege_escalation
    (actor current next : authorization.permission.Permissions)
    (hok : policy.can_change_role_decision actor current next = ok true) :
    authorization.permission.Permissions.contains actor
      authorization.permission.Permission.ManageRoles = ok true ∧
    authorization.permission.Permissions.includes actor current = ok true ∧
    authorization.permission.Permissions.includes actor next = ok true := by
  unfold policy.can_change_role_decision at hok
  have hbit : authorization.permission.Permission.bit
      authorization.permission.Permission.ManageRoles = ok 1024#u16 := by
    unfold authorization.permission.Permission.bit
    simp [Aeneas.Std.lift]
    rfl
  have hmr_eq : authorization.permission.Permissions.contains actor
      authorization.permission.Permission.ManageRoles =
      ok ((actor &&& 1024#u16) != 0#u16) := by
    unfold authorization.permission.Permissions.contains
    rw [hbit]
    simp only [Aeneas.Std.lift, bind_ok]
  rw [hmr_eq] at hok ⊢
  simp only [bind_ok] at hok
  by_cases hmr : ((actor &&& 1024#u16) != 0#u16) = true
  · simp only [hmr, ↓reduceIte] at hok
    have ⟨hc, hn⟩ := (RefmdInvariants.Permissions.includes_union_iff actor current next).mp hok
    exact ⟨by rw [hmr], hc, hn⟩
  · simp only [hmr] at hok
    cases RefmdInvariants.Permissions.ok_inj hok

/-- RBAC Rule 6: the last owner (`owner_count <= 1`) can never be removed or
    demoted to a non-owner role. -/
theorem last_owner_preserved (owner_count : Std.Usize) (hle : owner_count <= 1#usize) :
    policy.preserves_workspace_owner true false owner_count = ok false := by
  unfold policy.preserves_workspace_owner
  simp [bind_ok, hle]

/-- Universal single-dominating-key invariant (threat model, C5):
    `needs_key_replacement_decision` returns `false` if and only if there is
    exactly 1 active workspace key AND all removals are causally dominated AND
    all device revocations are covered. -/
theorem needs_key_replacement_iff
    (active_keys : Std.Usize) (all_rem all_rev : Bool) :
    policy.needs_key_replacement_decision active_keys all_rem all_rev = ok false ↔
      (active_keys = 1#usize ∧ all_rem = true ∧ all_rev = true) := by
  unfold policy.needs_key_replacement_decision
  by_cases h1 : active_keys = 1#usize
  · subst h1
    cases all_rem <;> cases all_rev <;> simp [bind_ok]
  · have hne : (active_keys != 1#usize) = true := by simp [h1]
    simp only [hne, ↓reduceIte, h1, false_and, iff_false]
    intro h
    cases RefmdInvariants.Permissions.ok_inj h

private theorem list_getElem!_eq {α : Type _} [Inhabited α] (l : List α) (i : Nat)
    (h : i < l.length) : l[i]! = l[i] := by
  rw [List.getElem!_eq_getElem?_getD, List.getElem?_eq_getElem h]; rfl

/-- Exact specification of `hash_eq`: total and returns `true` iff the two
    48-byte SHA-384 hashes are equal. -/
@[step]
theorem hash_eq_spec (a b : wire.types.Hash) :
    policy.hash_eq a b ⦃ res => res = true ↔ a = b ⦄ := by
  unfold policy.hash_eq policy.hash_eq_loop
  apply loop.spec_decr_nat
    (measure := fun st => 48 - st.2.2.val)
    (inv := fun st =>
      st.1 = a ∧ st.2.1 = b ∧ st.2.2.val ≤ 48 ∧
      ∀ k, k < st.2.2.val → a.val[k]! = b.val[k]!)
  · rintro ⟨a1, b1, i⟩ ⟨rfl, rfl, hle, hprev⟩
    dsimp at hle hprev
    unfold policy.hash_eq_loop.body
    by_cases hlt : i < 48#usize
    · simp only [hlt, ↓reduceIte]
      step*
      · refine ⟨by scalar_tac, ?_, by scalar_tac⟩
        intro k hk
        by_cases hki : k = i.val
        · subst hki
          rw [list_getElem!_eq a1.val i.val (by scalar_tac),
              list_getElem!_eq b1.val i.val (by scalar_tac)]
          exact UScalar.eq_of_val_eq (by scalar_tac)
        · exact hprev k (by scalar_tac)
    · simp only [hlt, ↓reduceIte, WP.spec_ok]
      constructor
      · intro _
        apply Aeneas.Std.Array.ext
        apply List.ext_getElem
        · rw [a1.property, b1.property]
        · intro k hk1 hk2
          have hk48 : k < 48 := by rw [a1.property] at hk1; exact hk1
          have heq := hprev k (by scalar_tac)
          rw [list_getElem!_eq a1.val k hk1, list_getElem!_eq b1.val k hk2] at heq
          exact heq
      · intro _; trivial
  · refine ⟨rfl, rfl, by simp, ?_⟩
    intro k hk; simp at hk

/-- Exact specification of `is_maximal_key`: total and returns `true` iff
    `key_id` does not appear anywhere in `parents`. -/
@[step]
theorem is_maximal_key_spec
    (key_id : wire.types.Hash) (parents : Slice wire.types.Hash) :
    policy.is_maximal_key key_id parents ⦃ res =>
      res = true ↔ ∀ i, i < parents.length → parents.val[i]! ≠ key_id ⦄ := by
  unfold policy.is_maximal_key policy.is_maximal_key_loop
  apply loop.spec_decr_nat
    (measure := fun i => parents.length - i.val)
    (inv := fun i =>
      i.val ≤ parents.length ∧
      ∀ j, j < i.val → parents.val[j]! ≠ key_id)
  · intro i ⟨hle, hprev⟩
    unfold policy.is_maximal_key_loop.body
      CoreModels.core.slice.Slice.len CoreModels.rust_primitives.slice.slice_length
    simp only [bind_ok]
    by_cases hlt : i < parents.len
    · simp only [hlt, ↓reduceIte]
      step*
      · constructor
        · intro hf; cases hf
        · intro hall
          have hne := hall i.val (by scalar_tac)
          rw [list_getElem!_eq parents.val i.val (by scalar_tac), ← h_post1] at hne
          exact absurd (b_post.mp ‹_›) hne
      · refine ⟨by scalar_tac, ?_, by scalar_tac⟩
        intro j hj
        by_cases hji : j = i.val
        · subst hji
          rw [list_getElem!_eq parents.val i.val (by scalar_tac), ← h_post1]
          intro heq
          have hb : b = true := b_post.mpr heq
          simp_all
        · exact hprev j (by scalar_tac)
    · simp only [hlt, ↓reduceIte, WP.spec_ok]
      constructor
      · intro _ j hj; exact hprev j (by scalar_tac)
      · intro _; trivial
  · refine ⟨Nat.zero_le _, ?_⟩
    intro j hj; simp at hj

/-- Any key superseded by a parent reference is never maximal. -/
theorem is_maximal_key_rejects_superseded
    (key_id : wire.types.Hash) (parents : Slice wire.types.Hash)
    (i : Nat) (hi : i < parents.length) (hsup : parents.val[i]! = key_id) :
    policy.is_maximal_key key_id parents ⦃ res => res = false ⦄ := by
  apply WP.spec_mono (is_maximal_key_spec key_id parents)
  intro res hres
  cases res with
  | false => rfl
  | true => exact absurd hsup (hres.mp rfl i hi)

/-- Arrival-order independence of `is_maximal_key`: if two parent lists contain
    the exact same set of hashes (in any order or multiplicity), `is_maximal_key`
    produces the exact same result on both. -/
theorem is_maximal_key_order_independent
    (key_id : wire.types.Hash) (p1 p2 : Slice wire.types.Hash)
    (hset : ∀ h, (∃ i, i < p1.length ∧ p1.val[i]! = h) ↔
                 (∃ j, j < p2.length ∧ p2.val[j]! = h)) :
    (do
      let r1 ← policy.is_maximal_key key_id p1
      let r2 ← policy.is_maximal_key key_id p2
      ok (r1, r2)) ⦃ r1 r2 => r1 = r2 ⦄ := by
  apply WP.spec_bind (is_maximal_key_spec key_id p1)
  intro r1 hr1
  apply WP.spec_bind (is_maximal_key_spec key_id p2)
  intro r2 hr2
  simp only [WP.spec_ok]
  cases r1 <;> cases r2
  · rfl
  · exfalso
    have hnot1 : ¬(∀ i, i < p1.length → p1.val[i]! ≠ key_id) := by
      intro h; cases hr1.mpr h
    have hall2 : ∀ j, j < p2.length → p2.val[j]! ≠ key_id := hr2.mp rfl
    apply hnot1
    intro i hi heq
    rcases (hset key_id).mp ⟨i, hi, heq⟩ with ⟨j, hj, hj_eq⟩
    exact hall2 j hj hj_eq
  · exfalso
    have hnot2 : ¬(∀ j, j < p2.length → p2.val[j]! ≠ key_id) := by
      intro h; cases hr2.mpr h
    have hall1 : ∀ i, i < p1.length → p1.val[i]! ≠ key_id := hr1.mp rfl
    apply hnot2
    intro j hj heq
    rcases (hset key_id).mpr ⟨j, hj, heq⟩ with ⟨i, hi, hi_eq⟩
    exact hall1 i hi hi_eq
  · rfl

private def HashLtProp (a b : wire.types.Hash) : Prop :=
  ∃ j, j < 48 ∧ (∀ k, k < j → a.val[k]! = b.val[k]!) ∧ a.val[j]!.val < b.val[j]!.val

private theorem hash_lt_prop_asym {a b : wire.types.Hash}
    (hab : HashLtProp a b) (hba : HashLtProp b a) : False := by
  rcases hab with ⟨j1, _, h1_eq, h1_lt⟩
  rcases hba with ⟨j2, _, h2_eq, h2_lt⟩
  by_cases hlt : j1 < j2
  · have := h2_eq j1 hlt; rw [this] at h1_lt; omega
  · by_cases hgt : j2 < j1
    · have := h1_eq j2 hgt; rw [this] at h2_lt; omega
    · have heq : j1 = j2 := by omega
      subst heq; omega

private theorem hash_lt_prop_trans {a b c : wire.types.Hash}
    (hab : HashLtProp a b) (hbc : HashLtProp b c) : HashLtProp a c := by
  rcases hab with ⟨j1, hj1, h1_eq, h1_lt⟩
  rcases hbc with ⟨j2, hj2, h2_eq, h2_lt⟩
  by_cases hlt : j1 < j2
  · refine ⟨j1, hj1, ?_, ?_⟩
    · intro k hk; rw [h1_eq k hk, h2_eq k (by omega)]
    · rw [← h2_eq j1 hlt]; exact h1_lt
  · by_cases hgt : j2 < j1
    · refine ⟨j2, hj2, ?_, ?_⟩
      · intro k hk; rw [h1_eq k (by omega), h2_eq k hk]
      · rw [h1_eq j2 hgt]; exact h2_lt
    · have heq : j1 = j2 := by omega
      subst heq
      refine ⟨j1, hj1, ?_, by omega⟩
      intro k hk; rw [h1_eq k hk, h2_eq k hk]

private theorem hash_ne_exists_diff (a b : wire.types.Hash) (hne : a ≠ b) :
    ∃ j, j < 48 ∧ (∀ k, k < j → a.val[k]! = b.val[k]!) ∧ a.val[j]! ≠ b.val[j]! := by
  have hex : ∃ j, j < 48 ∧ a.val[j]! ≠ b.val[j]! := by
    by_contra hall
    apply hne
    apply Aeneas.Std.Array.ext
    apply List.ext_getElem
    · rw [a.property, b.property]
    · intro k hk1 hk2
      have hk48 : k < 48 := by rw [a.property] at hk1; exact hk1
      by_contra hdiff
      apply hall
      refine ⟨k, hk48, ?_⟩
      rw [list_getElem!_eq a.val k hk1, list_getElem!_eq b.val k hk2]
      exact hdiff
  let P : Nat → Prop := fun j => j < 48 ∧ a.val[j]! ≠ b.val[j]!
  have hdec : DecidablePred P := fun j => inferInstance
  let j0 := Nat.find hex
  have hj0 : P j0 := Nat.find_spec hex
  refine ⟨j0, hj0.1, ?_, hj0.2⟩
  intro k hk
  by_contra hdiff
  have hpk : P k := ⟨by omega, hdiff⟩
  exact Nat.find_min hex hk hpk

private theorem hash_lt_prop_trichotomy (a b : wire.types.Hash) :
    HashLtProp a b ∨ a = b ∨ HashLtProp b a := by
  by_cases hab : a = b
  · exact Or.inr (Or.inl hab)
  · rcases hash_ne_exists_diff a b hab with ⟨j, hj, heq, hne⟩
    have hval_ne : a.val[j]!.val ≠ b.val[j]!.val := by
      intro hv; apply hne
      exact UScalar.eq_of_val_eq hv
    by_cases hlt : a.val[j]!.val < b.val[j]!.val
    · exact Or.inl ⟨j, hj, heq, hlt⟩
    · refine Or.inr (Or.inr ⟨j, hj, ?_, by omega⟩)
      intro k hk; exact (heq k hk).symm

/-- Exact specification of `select_dominant_key_id`: returns `b` iff
    `HashLtProp a b`, otherwise `a`. -/
@[step]
theorem select_dominant_key_id_spec (a b : wire.types.Hash) :
    policy.select_dominant_key_id a b ⦃ res =>
      (HashLtProp a b → res = b) ∧ (¬HashLtProp a b → res = a) ⦄ := by
  unfold policy.select_dominant_key_id
  apply WP.spec_bind (RefmdInvariants.MerkleAndOrdering.hash_lt_spec a b)
  intro b1 hb1
  cases b1 with
  | true =>
    simp only [↓reduceIte, WP.spec_ok]
    exact ⟨fun _ => trivial, fun hnot => absurd (hb1.mp rfl) hnot⟩
  | false =>
    simp only [Bool.false_eq_true, ↓reduceIte, WP.spec_ok]
    exact ⟨fun hlt => False.elim (Bool.false_ne_true (hb1.mpr hlt)), fun _ => trivial⟩

/-- Tie-break idempotence: `select_dominant_key_id a a = a`. -/
theorem select_dominant_key_id_idem (a : wire.types.Hash) :
    policy.select_dominant_key_id a a ⦃ res => res = a ⦄ := by
  apply WP.spec_mono (select_dominant_key_id_spec a a)
  intro res ⟨_, hnot⟩
  apply hnot
  rintro ⟨j, _, _, hlt⟩
  omega

/-- Tie-break commutativity (arrival-order independence):
    `select_dominant_key_id a b = select_dominant_key_id b a`. -/
theorem select_dominant_key_id_comm (a b : wire.types.Hash) :
    (do
      let r1 ← policy.select_dominant_key_id a b
      let r2 ← policy.select_dominant_key_id b a
      ok (r1, r2)) ⦃ r1 r2 => r1 = r2 ⦄ := by
  apply WP.spec_bind (select_dominant_key_id_spec a b)
  rintro r1 ⟨h1_lt, h1_nlt⟩
  apply WP.spec_bind (select_dominant_key_id_spec b a)
  rintro r2 ⟨h2_lt, h2_nlt⟩
  simp only [WP.spec_ok]
  change r1 = r2
  rcases hash_lt_prop_trichotomy a b with hab | rfl | hba
  · have hnba : ¬HashLtProp b a := fun h => hash_lt_prop_asym hab h
    rw [h1_lt hab, h2_nlt hnba]
  · have hnaa : ¬HashLtProp a a := fun ⟨_, _, _, h⟩ => by omega
    rw [h1_nlt hnaa, h2_nlt hnaa]
  · have hnab : ¬HashLtProp a b := fun h => hash_lt_prop_asym h hba
    rw [h1_nlt hnab, h2_lt hba]

/-- Tie-break associativity (merge-grouping independence):
    `select_dominant_key_id (select_dominant_key_id a b) c =
     select_dominant_key_id a (select_dominant_key_id b c)`. -/
theorem select_dominant_key_id_assoc (a b c : wire.types.Hash) :
    (do
      let ab ← policy.select_dominant_key_id a b
      let lhs ← policy.select_dominant_key_id ab c
      let bc ← policy.select_dominant_key_id b c
      let rhs ← policy.select_dominant_key_id a bc
      ok (lhs, rhs)) ⦃ lhs rhs => lhs = rhs ⦄ := by
  apply WP.spec_bind (select_dominant_key_id_spec a b)
  rintro ab ⟨hab_lt, hab_nlt⟩
  apply WP.spec_bind (select_dominant_key_id_spec ab c)
  rintro lhs ⟨hlhs_lt, hlhs_nlt⟩
  apply WP.spec_bind (select_dominant_key_id_spec b c)
  rintro bc ⟨hbc_lt, hbc_nlt⟩
  apply WP.spec_bind (select_dominant_key_id_spec a bc)
  rintro rhs ⟨hrhs_lt, hrhs_nlt⟩
  simp only [WP.spec_ok]
  change lhs = rhs
  by_cases h1 : HashLtProp a b
  · have hab_eq : ab = b := hab_lt h1
    rw [hab_eq] at hlhs_lt hlhs_nlt
    by_cases h2 : HashLtProp b c
    · have hbc_eq : bc = c := hbc_lt h2
      rw [hbc_eq] at hrhs_lt hrhs_nlt
      rw [hlhs_lt h2, hrhs_lt (hash_lt_prop_trans h1 h2)]
    · have hbc_eq : bc = b := hbc_nlt h2
      rw [hbc_eq] at hrhs_lt hrhs_nlt
      rw [hlhs_nlt h2, hrhs_lt h1]
  · have hab_eq : ab = a := hab_nlt h1
    rw [hab_eq] at hlhs_lt hlhs_nlt
    by_cases h2 : HashLtProp b c
    · have hbc_eq : bc = c := hbc_lt h2
      rw [hbc_eq] at hrhs_lt hrhs_nlt
      by_cases h3 : HashLtProp a c
      · rw [hlhs_lt h3, hrhs_lt h3]
      · rw [hlhs_nlt h3, hrhs_nlt h3]
    · have hbc_eq : bc = b := hbc_nlt h2
      rw [hbc_eq] at hrhs_lt hrhs_nlt
      have hnac : ¬HashLtProp a c := by
        intro hac
        rcases hash_lt_prop_trichotomy a b with hab | rfl | hba
        · exact h1 hab
        · exact h2 hac
        · exact h2 (hash_lt_prop_trans hba hac)
      rw [hlhs_nlt hnac, hrhs_nlt h1]

/-- Federated invite replay prevention: an already-consumed invite is ALWAYS
    rejected regardless of expiry, inviter permissions, or signatures. -/
theorem federated_invite_rejects_consumed
    (expired inviter_can_invite sigs_valid : Bool) :
    policy.can_accept_federated_invite_decision true expired inviter_can_invite sigs_valid =
      ok false := by
  unfold policy.can_accept_federated_invite_decision
  rfl

/-- Federated invite expiry enforcement: an expired invite is ALWAYS rejected. -/
theorem federated_invite_rejects_expired
    (consumed inviter_can_invite sigs_valid : Bool) :
    policy.can_accept_federated_invite_decision consumed true inviter_can_invite sigs_valid =
      ok false := by
  unfold policy.can_accept_federated_invite_decision
  cases consumed <;> rfl

/-- Federated invite authorization enforcement: an invite from an unauthorized
    inviter is ALWAYS rejected. -/
theorem federated_invite_rejects_unauthorized_inviter
    (consumed expired sigs_valid : Bool) :
    policy.can_accept_federated_invite_decision consumed expired false sigs_valid =
      ok false := by
  unfold policy.can_accept_federated_invite_decision
  cases consumed <;> cases expired <;> rfl

/-- Federated invite signature enforcement: an invite with invalid signatures
    is ALWAYS rejected. -/
theorem federated_invite_rejects_invalid_sigs
    (consumed expired inviter_can_invite : Bool) :
    policy.can_accept_federated_invite_decision consumed expired inviter_can_invite false =
      ok false := by
  unfold policy.can_accept_federated_invite_decision
  cases consumed <;> cases expired <;> cases inviter_can_invite <;> rfl

/-- Exact characterization of `can_accept_federated_invite_decision`. -/
theorem federated_invite_accept_iff
    (consumed expired inviter_can_invite sigs_valid : Bool) :
    policy.can_accept_federated_invite_decision consumed expired inviter_can_invite sigs_valid =
      ok true ↔
      (consumed = false ∧ expired = false ∧ inviter_can_invite = true ∧ sigs_valid = true) := by
  unfold policy.can_accept_federated_invite_decision
  cases consumed <;> cases expired <;> cases inviter_can_invite <;> cases sigs_valid <;> simp

end RefmdInvariants.StateResolution
