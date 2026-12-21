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

private theorem vec_new_spec (T : Type _) :
    CoreModels.alloc.vec.Vec.new T ⦃ (v : Slice T) => v.val = [] ∧ v.length = 0 ⦄ := by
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

private theorem reader_u8_single_byte (bs : Slice Std.U8) (b : Std.U8)
    (hval : bs.val = [b]) :
    (do
      let (res, r') ← wire.codec.Reader.u8 { bytes := bs }
      let fin ← wire.codec.Reader.finish r'
      ok (res, fin)) ⦃ res fin =>
        res = core.result.Result.Ok b ∧ fin = core.result.Result.Ok () ⦄ := by
  have htake : wire.codec.Reader.take { bytes := bs } 1#usize ⦃ p =>
      ∃ taken rest, p = (core.result.Result.Ok taken, { bytes := rest }) ∧
        taken.val = [b] ∧ rest.val = [] ⦄ := by
    unfold wire.codec.Reader.take CoreModels.core.slice.Slice.len
      CoreModels.rust_primitives.slice.slice_length
      CoreModels.core.slice.Slice.split_at CoreModels.rust_primitives.slice.slice_split_at
    simp only [bind_ok]
    have hlen : bs.length = 1 := by simp [Slice.length, hval]
    have hne : ¬(bs.len < 1#usize) := by scalar_tac
    simp only [hne, ↓reduceIte]
    step as ⟨taken, rest, _, _, hx1, hx2⟩
    exact ⟨taken, rest, by simp [hval, hx1, hx2]⟩
  have hread : wire.codec.Reader.u8 { bytes := bs } ⦃ p =>
      p.1 = core.result.Result.Ok b ∧ p.2.bytes.val = [] ⦄ := by
    unfold wire.codec.Reader.u8
    apply WP.spec_bind htake
    rintro ⟨r, self1⟩ ⟨taken, rest, hpeq, htaken, hrest⟩
    injection hpeq with hr hself
    subst hr; subst hself
    simp only [CoreModels.core.result.Result.Insts.CoreOpsTry_traitTry.branch,
      CoreModels.core.result.Result.Insts.CoreOpsTry_traitTryTResultInfallibleE.branch]
    have ht_len : taken.length = 1 := by simp [Slice.length, htaken]
    step as ⟨i, _, hi⟩
    refine ⟨?_, hrest⟩
    congr 1
    simpa [htaken] using hi
  apply WP.spec_bind hread
  rintro ⟨res, r'⟩ ⟨hres, hrem⟩
  dsimp at hres hrem
  unfold wire.codec.Reader.finish CoreModels.core.slice.Slice.is_empty
    CoreModels.core.slice.Slice.len CoreModels.rust_primitives.slice.slice_length
  simp only [bind_ok]
  have hr0 : r'.bytes.len = 0#usize := by
    have : r'.bytes.length = 0 := by simp [Slice.length, hrem]
    scalar_tac
  simp [hr0, hres]

/-- Canonical round-trip for `u8`: encoding `b` with `Writer::u8` into an empty
    `Writer` and decoding with `Reader::u8` followed by `Reader::finish` succeeds
    without panic and recovers the exact byte `b`. -/
theorem u8_encode_decode_round_trip (b : Std.U8) :
    (do
      let empty_vec ← alloc.vec.Vec.new Std.U8
      let w ← wire.codec.Writer.u8 { bytes := empty_vec } b
      let (res, r') ← wire.codec.Reader.u8 { bytes := w.bytes }
      let fin ← wire.codec.Reader.finish r'
      ok (res, fin)) ⦃ res fin =>
        res = core.result.Result.Ok b ∧ fin = core.result.Result.Ok () ⦄ := by
  apply WP.spec_bind (vec_new_spec Std.U8)
  rintro empty_vec ⟨hempty_val, hempty_len⟩
  have hw : wire.codec.Writer.u8 { bytes := empty_vec } b ⦃ w =>
      (w.bytes : Slice Std.U8).val = [b] ∧ (w.bytes : Slice Std.U8).length = 1 ⦄ := by
    unfold wire.codec.Writer.u8
    have h1 : empty_vec.length + 1 ≤ Usize.max := by scalar_tac
    apply WP.spec_bind (vec_push_spec empty_vec b h1)
    rintro v ⟨hv_val, hv_len⟩
    simp only [WP.spec_ok]
    exact ⟨by simpa [hempty_val] using hv_val, by omega⟩
  apply WP.spec_bind hw
  rintro w ⟨hw_val, _⟩
  exact reader_u8_single_byte w.bytes b hw_val

/-- `Reader::u16` rejects any truncated buffer (`bytes.length < 2`) with
    `Err(Truncated)` leaving the reader unchanged. -/
theorem reader_u16_rejects_truncated (r : wire.codec.Reader)
    (hlt : r.bytes.length < 2) :
    wire.codec.Reader.u16 r ⦃ res r' =>
      res = core.result.Result.Err wire.Error.Truncated ∧ r' = r ⦄ := by
  unfold wire.codec.Reader.u16
  apply WP.spec_bind (reader_take_total_and_exact r 2#usize)
  rintro ⟨res, r'⟩ ⟨hshort, _⟩
  rcases hshort hlt with ⟨hres, hr'⟩
  subst hres; subst hr'
  simp [CoreModels.core.result.Result.Insts.CoreOpsTry_traitTry.branch,
    CoreModels.core.result.Result.Insts.CoreOpsTry_traitTryTResultInfallibleE.branch,
    CoreModels.core.result.Result.Insts.CoreOpsTry_traitFromResidualResultNeverE.from_residual,
    CoreModels.core.result.Result.Insts.CoreOpsTry_traitFromResidualResultInfallibleE.from_residual,
    CoreModels.core.convert.From.Blanket.from]

private theorem bv16_be_round_trip (x : BitVec 16) :
    ((BitVec.setWidth 16 (BitVec.setWidth 8 (x >>> 8))) <<< 8) |||
      (BitVec.setWidth 16 (BitVec.setWidth 8 x)) = x := by
  bv_decide

private theorem reader_u16_two_bytes (bs : Slice Std.U8) (v : Std.U16) (hi lo : Std.U8)
    (hhi : hi.bv = BitVec.setWidth 8 (v.bv >>> 8)) (hlo : lo.bv = BitVec.setWidth 8 v.bv)
    (hval : bs.val = [hi, lo]) :
    (do
      let (res, r') ← wire.codec.Reader.u16 { bytes := bs }
      let fin ← wire.codec.Reader.finish r'
      ok (res, fin)) ⦃ res fin =>
        res = core.result.Result.Ok v ∧ fin = core.result.Result.Ok () ⦄ := by
  have htake : wire.codec.Reader.take { bytes := bs } 2#usize ⦃ p =>
      ∃ taken rest, p = (core.result.Result.Ok taken, { bytes := rest }) ∧
        taken.val = [hi, lo] ∧ rest.val = [] ⦄ := by
    unfold wire.codec.Reader.take CoreModels.core.slice.Slice.len
      CoreModels.rust_primitives.slice.slice_length
      CoreModels.core.slice.Slice.split_at CoreModels.rust_primitives.slice.slice_split_at
    simp only [bind_ok]
    have hlen : bs.length = 2 := by simp [Slice.length, hval]
    have hne : ¬(bs.len < 2#usize) := by scalar_tac
    simp only [hne, ↓reduceIte]
    step as ⟨taken, rest, _, _, hx1, hx2⟩
    exact ⟨taken, rest, by simp [hval, hx1, hx2]⟩
  have hread : wire.codec.Reader.u16 { bytes := bs } ⦃ p =>
      p.1 = core.result.Result.Ok v ∧ p.2.bytes.val = [] ⦄ := by
    unfold wire.codec.Reader.u16
    apply WP.spec_bind htake
    rintro ⟨r, self1⟩ ⟨taken, rest, hpeq, htaken, hrest⟩
    injection hpeq with hr hself
    subst hr; subst hself
    simp only [CoreModels.core.result.Result.Insts.CoreOpsTry_traitTry.branch,
      CoreModels.core.result.Result.Insts.CoreOpsTry_traitTryTResultInfallibleE.branch]
    have ht_len : taken.length = 2 := by simp [Slice.length, htaken]
    step as ⟨b0, _, hb0⟩
    step as ⟨c0, hc0⟩
    step as ⟨shifted, _, hsh_bv⟩
    step as ⟨b1, _, hb1⟩
    step as ⟨c1, hc1⟩
    step as ⟨comb, _, hcomb_bv⟩
    refine ⟨?_, hrest⟩
    congr 1
    have hb0_eq : b0 = hi := by simpa [htaken] using hb0
    have hb1_eq : b1 = lo := by simpa [htaken] using hb1
    rw [hb0_eq] at hc0
    rw [hb1_eq] at hc1
    have hc0_bv : c0.bv = BitVec.setWidth 16 hi.bv := by rw [hc0]; rfl
    have hc1_bv : c1.bv = BitVec.setWidth 16 lo.bv := by rw [hc1]; rfl
    have hbv : comb.bv = v.bv := by
      calc comb.bv = shifted.bv ||| c1.bv := hcomb_bv
        _ = (c0.bv <<< 8) ||| c1.bv := congrArg (· ||| c1.bv) hsh_bv
        _ = ((BitVec.setWidth 16 hi.bv) <<< 8) ||| (BitVec.setWidth 16 lo.bv) := by
          rw [hc0_bv, hc1_bv]
        _ = ((BitVec.setWidth 16 (BitVec.setWidth 8 (v.bv >>> 8))) <<< 8) |||
            (BitVec.setWidth 16 (BitVec.setWidth 8 v.bv)) := by
          rw [hhi, hlo]
        _ = v.bv := bv16_be_round_trip v.bv
    cases comb; cases v; congr 1
  apply WP.spec_bind hread
  rintro ⟨res, r'⟩ ⟨hres, hrem⟩
  dsimp at hres hrem
  unfold wire.codec.Reader.finish CoreModels.core.slice.Slice.is_empty
    CoreModels.core.slice.Slice.len CoreModels.rust_primitives.slice.slice_length
  simp only [bind_ok]
  have hr0 : r'.bytes.len = 0#usize := by
    have : r'.bytes.length = 0 := by simp [Slice.length, hrem]
    scalar_tac
  simp [hr0, hres]

/-- Canonical round-trip for `u16`: encoding `v` big-endian with `Writer::u16`
    into an empty `Writer` and decoding with `Reader::u16` followed by
    `Reader::finish` succeeds without panic and recovers the exact `v`. -/
theorem u16_encode_decode_round_trip (v : Std.U16) :
    (do
      let empty_vec ← alloc.vec.Vec.new Std.U8
      let w ← wire.codec.Writer.u16 { bytes := empty_vec } v
      let (res, r') ← wire.codec.Reader.u16 { bytes := w.bytes }
      let fin ← wire.codec.Reader.finish r'
      ok (res, fin)) ⦃ res fin =>
        res = core.result.Result.Ok v ∧ fin = core.result.Result.Ok () ⦄ := by
  apply WP.spec_bind (vec_new_spec Std.U8)
  rintro empty_vec ⟨hempty_val, hempty_len⟩
  have hw : wire.codec.Writer.u16 { bytes := empty_vec } v ⦃ w =>
      ∃ hi lo : Std.U8,
        hi.bv = BitVec.setWidth 8 (v.bv >>> 8) ∧ lo.bv = BitVec.setWidth 8 v.bv ∧
        (w.bytes : Slice Std.U8).val = [hi, lo] ∧
        (w.bytes : Slice Std.U8).length = 2 ⦄ := by
    unfold wire.codec.Writer.u16
    step as ⟨i, _, hi_bv⟩
    have hhi_cast : (UScalar.cast .U8 i).bv = BitVec.setWidth 8 (v.bv >>> 8) :=
      congrArg (BitVec.setWidth 8) hi_bv
    have hlo_cast : (UScalar.cast .U8 v).bv = BitVec.setWidth 8 v.bv := rfl
    simp only [Aeneas.Std.lift, bind_ok]
    have h1 : empty_vec.length + 1 ≤ Usize.max := by scalar_tac
    apply WP.spec_bind (vec_push_spec empty_vec (UScalar.cast .U8 i) h1)
    rintro v1 ⟨hv1_val, hv1_len⟩
    have h2 : v1.length + 1 ≤ Usize.max := by scalar_tac
    apply WP.spec_bind (vec_push_spec v1 (UScalar.cast .U8 v) h2)
    rintro v2 ⟨hv2_val, hv2_len⟩
    simp only [WP.spec_ok]
    refine ⟨UScalar.cast .U8 i, UScalar.cast .U8 v, hhi_cast, hlo_cast, ?_, by omega⟩
    simp [hv2_val, hv1_val, hempty_val]
  apply WP.spec_bind hw
  rintro w ⟨hi, lo, hhi, hlo, hw_val, _⟩
  exact reader_u16_two_bytes w.bytes v hi lo hhi hlo hw_val

end RefmdInvariants.WireCodec
