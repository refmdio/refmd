/- Machine-checked proofs for resource purge tombstone permanent-refusal and
   authorization invariants (`crates/protocol/src/policy.rs`). -/
import Invariants.Extraction
import Invariants.Verification.Permissions

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
open refmd_protocol

namespace RefmdInvariants.PurgeTombstone

/-- Once a resource is purged (`purged = true`), every non-tombstone admission
    (content update batch, resource key item, trash event, or server request)
    is permanently rejected. -/
theorem purged_resource_rejects_non_tombstone_admission :
    policy.can_admit_after_purge true false = ok false := by
  unfold policy.can_admit_after_purge
  rfl

/-- An unpurged resource (`purged = false`) is never blocked by the purge gate. -/
theorem unpurged_resource_allows_admission (is_control_tombstone : Bool) :
    policy.can_admit_after_purge false is_control_tombstone = ok true := by
  unfold policy.can_admit_after_purge
  rfl

/-- Exact characterization of `can_admit_after_purge`: admission passes iff the
    resource has not been purged or the object is itself a control purge
    tombstone. -/
theorem can_admit_after_purge_iff (purged is_control_tombstone : Bool) :
    policy.can_admit_after_purge purged is_control_tombstone = ok true ↔
      (purged = false ∨ is_control_tombstone = true) := by
  unfold policy.can_admit_after_purge
  cases purged <;> cases is_control_tombstone <;> simp

/-- A workspace owner is always authorized to issue a resource purge tombstone. -/
theorem owner_can_always_purge (actor_perms : authorization.permission.Permissions) :
    policy.can_purge_resource_decision actor_perms true = ok true := by
  unfold policy.can_purge_resource_decision
  rfl

/-- A non-owner without `Permission::Purge` can NEVER purge a resource. -/
theorem unauthorized_actor_cannot_purge
    (actor_perms : authorization.permission.Permissions)
    (hno : authorization.permission.Permissions.contains actor_perms
      authorization.permission.Permission.Purge = ok false) :
    policy.can_purge_resource_decision actor_perms false = ok false := by
  unfold policy.can_purge_resource_decision
  simpa using hno

/-- Exact characterization of `can_purge_resource_decision`: an actor may purge
    iff they are a workspace owner or hold `Permission::Purge`. -/
theorem can_purge_resource_iff
    (actor_perms : authorization.permission.Permissions) (is_owner : Bool) :
    policy.can_purge_resource_decision actor_perms is_owner = ok true ↔
      (is_owner = true ∨
        authorization.permission.Permissions.contains actor_perms
          authorization.permission.Permission.Purge = ok true) := by
  unfold policy.can_purge_resource_decision
  cases is_owner <;> simp

end RefmdInvariants.PurgeTombstone
