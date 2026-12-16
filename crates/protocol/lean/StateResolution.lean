/- Machine-checked proofs for DAG state-resolution RBAC, PowerTier, LWW slot
   protection, and C5 universal key dominance (`crates/protocol/src/policy.rs`). -/
import Invariants.Extraction
import Invariants.Verification.Permissions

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

end RefmdInvariants.StateResolution
