/- Machine-checked proofs for `crates/protocol/src/wire/codec.rs` core primitives. -/
import Invariants.Extraction

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
open refmd_protocol

namespace RefmdInvariants.WireCodec

/-- `prefix_size` never panics and always returns 1, 2, or 4 bytes. -/
theorem prefix_size_valid_range (ceiling : Std.U64) :
    wire.codec.prefix_size ceiling ⦃ sz =>
      sz = 1#usize ∨ sz = 2#usize ∨ sz = 4#usize ⦄ := by
  unfold wire.codec.prefix_size
  by_cases h1 : ceiling <= 255#u64
  · simp [h1]
  · by_cases h2 : ceiling <= 65535#u64
    · simp [h1, h2]
    · simp [h1, h2]

/-- `prefix_size` matches the exact TLS 1.3 length-prefix boundaries. -/
theorem prefix_size_exact_boundaries (ceiling : Std.U64) :
    (ceiling <= 255#u64 → wire.codec.prefix_size ceiling = ok 1#usize) ∧
    (¬(ceiling <= 255#u64) ∧ ceiling <= 65535#u64 → wire.codec.prefix_size ceiling = ok 2#usize) ∧
    (¬(ceiling <= 65535#u64) → wire.codec.prefix_size ceiling = ok 4#usize) := by
  unfold wire.codec.prefix_size
  refine ⟨?_, ?_, ?_⟩
  · intro h1; simp [h1]
  · rintro ⟨h1, h2⟩; simp [h1, h2]
  · intro h2
    have h1 : ¬(ceiling <= 255#u64) := by
      intro hc
      apply h2
      have : ceiling.val ≤ 255 := hc
      show ceiling.val ≤ 65535
      omega
    simp [h1, h2]

/-- `prefix_size` is monotonically non-decreasing in `ceiling`. -/
theorem prefix_size_monotone (a b : Std.U64) (h : a <= b) :
    ∃ sa sb, wire.codec.prefix_size a = ok sa ∧
      wire.codec.prefix_size b = ok sb ∧ sa.val ≤ sb.val := by
  unfold wire.codec.prefix_size
  have hab : a.val ≤ b.val := h
  by_cases ha1 : a <= 255#u64
  · by_cases hb1 : b <= 255#u64
    · exact ⟨1#usize, 1#usize, by simp [ha1], by simp [hb1], by decide⟩
    · by_cases hb2 : b <= 65535#u64
      · exact ⟨1#usize, 2#usize, by simp [ha1], by simp [hb1, hb2], by decide⟩
      · exact ⟨1#usize, 4#usize, by simp [ha1], by simp [hb1, hb2], by decide⟩
  · have hb1 : ¬(b <= 255#u64) := by
      intro hb
      apply ha1
      have : b.val ≤ 255 := hb
      show a.val ≤ 255
      omega
    by_cases ha2 : a <= 65535#u64
    · by_cases hb2 : b <= 65535#u64
      · exact ⟨2#usize, 2#usize, by simp [ha1, ha2], by simp [hb1, hb2], by decide⟩
      · exact ⟨2#usize, 4#usize, by simp [ha1, ha2], by simp [hb1, hb2], by decide⟩
    · have hb2 : ¬(b <= 65535#u64) := by
        intro hb
        apply ha2
        have : b.val ≤ 65535 := hb
        show a.val ≤ 65535
        omega
      exact ⟨4#usize, 4#usize, by simp [ha1, ha2], by simp [hb1, hb2], by decide⟩

/-- `Reader.finish` accepts if and only if zero trailing bytes remain; any
    non-empty remainder returns `Err(TrailingBytes)`. -/
theorem reader_finish_rejects_trailing_bytes (r : wire.codec.Reader) :
    wire.codec.Reader.finish r ⦃ res =>
      (r.bytes.length = 0 → res = core.result.Result.Ok ()) ∧
      (r.bytes.length ≠ 0 → res = core.result.Result.Err wire.Error.TrailingBytes) ⦄ := by
  unfold wire.codec.Reader.finish CoreModels.core.slice.Slice.is_empty
    CoreModels.core.slice.Slice.len CoreModels.rust_primitives.slice.slice_length
  simp only [bind_ok]
  by_cases h0 : r.bytes.len = 0#usize
  · have hl : r.bytes.length = 0 := by scalar_tac
    simp [h0, hl]
  · have hl : r.bytes.length ≠ 0 := by
      intro hz; apply h0; scalar_tac
    simp [h0, hl]

/-- `Reader.take` never panics: on truncated buffers (`r.bytes.length < n.val`),
    it returns `Err(Truncated)` leaving the reader unchanged; otherwise it splits
    exact `n` bytes off the front and preserves total byte count. -/
theorem reader_take_total_and_exact (r : wire.codec.Reader) (n : Std.Usize) :
    wire.codec.Reader.take r n ⦃ res r' =>
      (r.bytes.length < n.val →
        res = core.result.Result.Err wire.Error.Truncated ∧ r' = r) ∧
      (n.val ≤ r.bytes.length →
        ∃ taken, res = core.result.Result.Ok taken ∧
          taken.length = n.val ∧ r'.bytes.length + n.val = r.bytes.length) ⦄ := by
  unfold wire.codec.Reader.take CoreModels.core.slice.Slice.len
    CoreModels.rust_primitives.slice.slice_length
  simp only [bind_ok]
  by_cases hlt : r.bytes.len < n
  · simp only [hlt, ↓reduceIte, WP.spec_ok]
    exact ⟨fun _ => ⟨rfl, rfl⟩, fun hle => by scalar_tac⟩
  · simp only [hlt, ↓reduceIte]
    unfold CoreModels.core.slice.Slice.split_at CoreModels.rust_primitives.slice.slice_split_at
    step*

end RefmdInvariants.WireCodec
