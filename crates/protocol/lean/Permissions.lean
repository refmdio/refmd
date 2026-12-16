/- Machine-checked proofs for `crates/protocol/src/authorization/permission.rs`. -/
import Invariants.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
open refmd_protocol

namespace RefmdInvariants.Permissions

private theorem u16_eq_of_bv_eq {a b : Std.U16} (h : a.bv = b.bv) : a = b := by
  cases a; cases b; cases h; rfl

theorem ok_inj {α : Type _} {a b : α} (h : (ok a : RustM α) = ok b) : a = b := by
  have hs : WP.spec (ok a) (· = a) := (WP.spec_ok a).mpr rfl
  rw [h, WP.spec_ok] at hs
  exact hs.symm

/-- `Permissions.from_bits` rejects every bitmask with reserved bit 15 set
    (`bits > 0x7fff`) and accepts every valid 15-bit mask (`bits <= 0x7fff`),
    preserving the exact bits without panic. -/
theorem from_bits_canonical (bits : Std.U16) :
    (bits.val ≤ 32767 →
      authorization.permission.Permissions.from_bits bits =
        ok (core.result.Result.Ok bits)) ∧
    (bits.val > 32767 →
      authorization.permission.Permissions.from_bits bits =
        ok (core.result.Result.Err wire.Error.InvalidValue)) := by
  unfold authorization.permission.Permissions.from_bits
  have hdef : authorization.permission.Permissions.DEFINED = 32767#u16 := by
    unfold authorization.permission.Permissions.DEFINED; rfl
  rw [hdef]
  simp only [Aeneas.Std.lift, bind_ok]
  constructor
  · intro hle
    have hbv : bits.bv ≤ 32767#16 := hle
    have hzero : (bits &&& ~~~(32767#u16)) = 0#u16 := by
      apply u16_eq_of_bv_eq
      change bits.bv &&& ~~~(32767#16) = 0#16
      bv_decide
    simp only [hzero, ↓reduceIte]
  · intro hgt
    have hne : (bits &&& ~~~(32767#u16)) ≠ 0#u16 := by
      intro heq
      have h0 : bits.bv &&& ~~~(32767#16) = 0#16 := congrArg UScalar.bv heq
      have hle : bits.bv ≤ 32767#16 := by bv_decide
      have : bits.val ≤ 32767 := hle
      omega
    simp only [hne, ↓reduceIte]

/-- Round-trip: decoding valid bits with `from_bits` and calling `bits` recovers
    the original `u16`. -/
theorem from_bits_round_trip (raw : Std.U16) (hle : raw.val ≤ 32767) :
    (do
      let res ← authorization.permission.Permissions.from_bits raw
      match res with
      | core.result.Result.Ok p => authorization.permission.Permissions.bits p
      | core.result.Result.Err _ => ok 0#u16) = ok raw := by
  have h := (from_bits_canonical raw).1 hle
  rw [h]
  simp only [bind_ok, authorization.permission.Permissions.bits]

/-- Helper: unpack `includes a b = ok true` into a BitVec equation. -/
private theorem includes_eq_bv {a b : authorization.permission.Permissions}
    (h : authorization.permission.Permissions.includes a b = ok true) :
    b.bv &&& ~~~a.bv = 0#16 := by
  unfold authorization.permission.Permissions.includes at h
  simp only [Aeneas.Std.lift, bind_ok] at h
  have h0 : (b &&& ~~~a) = 0#u16 := of_decide_eq_true (ok_inj h)
  exact congrArg UScalar.bv h0

/-- Helper: pack a BitVec equation into `includes a b = ok true`. -/
private theorem bv_to_includes {a b : authorization.permission.Permissions}
    (h : b.bv &&& ~~~a.bv = 0#16) :
    authorization.permission.Permissions.includes a b = ok true := by
  unfold authorization.permission.Permissions.includes
  simp only [Aeneas.Std.lift, bind_ok]
  have h0 : (b &&& ~~~a) = 0#u16 := u16_eq_of_bv_eq h
  rw [h0]
  rfl

/-- `Permissions.includes` is reflexive: every permission set includes itself. -/
theorem includes_refl (a : authorization.permission.Permissions) :
    authorization.permission.Permissions.includes a a = ok true := by
  apply bv_to_includes
  bv_decide

/-- `Permissions.includes` is antisymmetric: mutual inclusion implies equality. -/
theorem includes_antisymm (a b : authorization.permission.Permissions)
    (hab : authorization.permission.Permissions.includes a b = ok true)
    (hba : authorization.permission.Permissions.includes b a = ok true) :
    a = b := by
  have h1 := includes_eq_bv hab
  have h2 := includes_eq_bv hba
  apply u16_eq_of_bv_eq
  bv_decide

/-- `Permissions.includes` is transitive: if `a` includes `b` and `b` includes
    `c`, then `a` includes `c`. -/
theorem includes_trans (a b c : authorization.permission.Permissions)
    (hab : authorization.permission.Permissions.includes a b = ok true)
    (hbc : authorization.permission.Permissions.includes b c = ok true) :
    authorization.permission.Permissions.includes a c = ok true := by
  have h1 := includes_eq_bv hab
  have h2 := includes_eq_bv hbc
  apply bv_to_includes
  bv_decide

/-- Restricted device scope bound: `role_perms.intersection(scope_perms)` is
    always included in BOTH `role_perms` and `scope_perms` (a restricted device
    can never gain permissions beyond its member role OR its certified scope). -/
theorem intersection_bounded_by_both
    (role_perms scope_perms : authorization.permission.Permissions) :
    ∃ eff,
      authorization.permission.Permissions.intersection role_perms scope_perms = ok eff ∧
      authorization.permission.Permissions.includes role_perms eff = ok true ∧
      authorization.permission.Permissions.includes scope_perms eff = ok true := by
  refine ⟨role_perms &&& scope_perms, ?_, ?_, ?_⟩
  · unfold authorization.permission.Permissions.intersection
    simp only [Aeneas.Std.lift, bind_ok]
  · apply bv_to_includes
    change (role_perms.bv &&& scope_perms.bv) &&& ~~~role_perms.bv = 0#16
    bv_decide
  · apply bv_to_includes
    change (role_perms.bv &&& scope_perms.bv) &&& ~~~scope_perms.bv = 0#16
    bv_decide

/-- RBAC non-escalation lemma: `actor.includes(a.union(b))` holds if and only
    if `actor` includes `a` AND `actor` includes `b`. -/
theorem includes_union_iff (actor a b : authorization.permission.Permissions) :
    (do
      let u ← authorization.permission.Permissions.union a b
      authorization.permission.Permissions.includes actor u) = ok true ↔
    (authorization.permission.Permissions.includes actor a = ok true ∧
     authorization.permission.Permissions.includes actor b = ok true) := by
  have hunion : authorization.permission.Permissions.union a b = ok (a ||| b) := by
    unfold authorization.permission.Permissions.union
    simp only [Aeneas.Std.lift, bind_ok]
  rw [hunion]
  simp only [bind_ok]
  constructor
  · intro h
    have hbv : (a.bv ||| b.bv) &&& ~~~actor.bv = 0#16 := includes_eq_bv h
    exact ⟨bv_to_includes (by bv_decide), bv_to_includes (by bv_decide)⟩
  · rintro ⟨ha, hb⟩
    have ha' := includes_eq_bv ha
    have hb' := includes_eq_bv hb
    apply bv_to_includes
    change (a.bv ||| b.bv) &&& ~~~actor.bv = 0#16
    bv_decide

/-- Every `Permission` variant maps to a concrete 16-bit mask without panic. -/
theorem permission_bit_ok (p : authorization.permission.Permission) :
    ∃ mask, authorization.permission.Permission.bit p = ok mask := by
  cases p
  · exact ⟨1#u16, by unfold authorization.permission.Permission.bit; simp [Aeneas.Std.lift]; rfl⟩
  · exact ⟨2#u16, by unfold authorization.permission.Permission.bit; simp [Aeneas.Std.lift]; rfl⟩
  · exact ⟨4#u16, by unfold authorization.permission.Permission.bit; simp [Aeneas.Std.lift]; rfl⟩
  · exact ⟨8#u16, by unfold authorization.permission.Permission.bit; simp [Aeneas.Std.lift]; rfl⟩
  · exact ⟨16#u16, by unfold authorization.permission.Permission.bit; simp [Aeneas.Std.lift]; rfl⟩
  · exact ⟨32#u16, by unfold authorization.permission.Permission.bit; simp [Aeneas.Std.lift]; rfl⟩
  · exact ⟨64#u16, by unfold authorization.permission.Permission.bit; simp [Aeneas.Std.lift]; rfl⟩
  · exact ⟨128#u16, by unfold authorization.permission.Permission.bit; simp [Aeneas.Std.lift]; rfl⟩
  · exact ⟨256#u16, by unfold authorization.permission.Permission.bit; simp [Aeneas.Std.lift]; rfl⟩
  · exact ⟨512#u16, by unfold authorization.permission.Permission.bit; simp [Aeneas.Std.lift]; rfl⟩
  · exact ⟨1024#u16, by unfold authorization.permission.Permission.bit; simp [Aeneas.Std.lift]; rfl⟩
  · exact ⟨2048#u16, by unfold authorization.permission.Permission.bit; simp [Aeneas.Std.lift]; rfl⟩
  · exact ⟨4096#u16, by unfold authorization.permission.Permission.bit; simp [Aeneas.Std.lift]; rfl⟩
  · exact ⟨8192#u16, by unfold authorization.permission.Permission.bit; simp [Aeneas.Std.lift]; rfl⟩
  · exact ⟨16384#u16, by unfold authorization.permission.Permission.bit; simp [Aeneas.Std.lift]; rfl⟩

/-- If `actor.includes(target)` and `target.contains(p)`, then `actor.contains(p)`. -/
theorem includes_preserves_contains
    (actor target : authorization.permission.Permissions)
    (p : authorization.permission.Permission)
    (hinc : authorization.permission.Permissions.includes actor target = ok true)
    (hhas : authorization.permission.Permissions.contains target p = ok true) :
    authorization.permission.Permissions.contains actor p = ok true := by
  have hbv := includes_eq_bv hinc
  rcases permission_bit_ok p with ⟨mask, hmask⟩
  unfold authorization.permission.Permissions.contains at hhas ⊢
  rw [hmask] at hhas ⊢
  simp only [Aeneas.Std.lift, bind_ok] at hhas ⊢
  have hne : (target &&& mask) ≠ 0#u16 := by
    have := ok_inj hhas
    simpa [bne_iff_ne] using this
  have hactor_ne : (actor &&& mask) ≠ 0#u16 := by
    intro hzero
    have h0 : actor.bv &&& mask.bv = 0#16 := congrArg UScalar.bv hzero
    apply hne
    apply u16_eq_of_bv_eq
    change target.bv &&& mask.bv = 0#16
    bv_decide
  simp [hactor_ne]

end RefmdInvariants.Permissions
