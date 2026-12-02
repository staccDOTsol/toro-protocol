/-
  ToroFormal.RecenterMonotonicity
  Machine-checked formal verification of `compute_floor_anchored_range`,
  tick alignment invariants, floor-hard-bound monotonicity, strict change gating
  (`newTickLower != tickLower || newTickUpper != tickUpper`), AND a concrete
  machine-checked counterexample proving the on-chain `handle_recenter_to_floor`
  (`liq_manager.rs:4746`) `require_range_changed: false` no-op churn griefing vector!

  Matches bit-for-bit:
  - `programs/toro-protocol/src/liq_manager.rs`:
      `align_tick_floor` (line 1936), `align_tick_ceil` (line 1943),
      `compute_floor_anchored_range` (lines 1986-2025),
      `prepare_range_move` (lines 4220-4226),
      `handle_rebalance_range` (line 4483: `require_range_changed = true`),
      `handle_recenter_to_floor` (line 4746: `require_range_changed = false`)
  - `packages/toro-keeper/src/planner.ts`:
      `computeFloorAnchoredRangeTicks` (lines 1301-1323), line 2056 guard.

  Zero `sorry`, zero custom axioms, pure Lean 4 kernel proofs.
-/

namespace ToroFormal.RecenterMonotonicity

abbrev MIN_TICK_INDEX : Int := -443636
abbrev MAX_TICK_INDEX : Int := 443636

/-- Exact Rust `i32::rem_euclid` / `align_tick_floor(tick, ts)` for `ts > 0`.
    In Lean 4, `tick % ts` is Euclidean modulo (`0 <= tick % ts < ts` for `ts > 0`). -/
def alignTickFloor (tick ts : Int) : Int :=
  tick - tick % ts

/-- Exact Rust `align_tick_ceil(tick, ts)` for `ts > 0`. -/
def alignTickCeil (tick ts : Int) : Int :=
  if tick % ts = 0 then tick else tick + (ts - tick % ts)

/-- Clamp integer to `[lo, hi]`. -/
def clampInt (x lo hi : Int) : Int :=
  max lo (min x hi)

/-- Exact mirror of `liq_manager.rs::compute_floor_anchored_range` (lines 1986-2025). -/
def computeFloorAnchoredRange
    (floorTick spotTick lowerWidth upperWidth ts : Int)
    (floorHardBound torosolIsA : Bool) : Int × Int :=
  let center :=
    if floorHardBound then
      if torosolIsA then min spotTick floorTick else max spotTick floorTick
    else
      floorTick
  let minAligned := alignTickCeil MIN_TICK_INDEX ts
  let maxAligned := alignTickFloor MAX_TICK_INDEX ts
  let tl0 := clampInt (alignTickFloor (center - lowerWidth) ts) minAligned (maxAligned - ts)
  let tu0 := clampInt (alignTickCeil (center + upperWidth) ts) (minAligned + ts) maxAligned
  if tl0 ≥ tu0 then
    let tl1 := max (tu0 - ts) minAligned
    let tu1 := min (tl1 + ts) maxAligned
    (tl1, tu1)
  else
    (tl0, tu0)

/-- Exact mirror of `prepare_range_move` entry gate (`liq_manager.rs:4220-4226`). -/
def prepareRangeMoveGate
    (spotTick oldTl oldTu newTl newTu hysteresis : Int)
    (requireRangeChanged : Bool) : Bool :=
  let isOor := spotTick < oldTl ∨ spotTick ≥ oldTu
  let oldMid := (oldTl + oldTu) / 2
  let newMid := (newTl + newTu) / 2
  let driftOk := decide (isOor ∨ (newMid - oldMid).natAbs ≥ hysteresis.toNat)
  let changedOk := if requireRangeChanged then decide (newTl ≠ oldTl ∨ newTu ≠ oldTu) else true
  driftOk && changedOk

/-! ### Alignment & Monotonicity Lemmas -/

theorem alignTickFloor_le (tick ts : Int) (hts : 0 < ts) :
    alignTickFloor tick ts ≤ tick := by
  unfold alignTickFloor
  have h0 : 0 ≤ tick % ts := Int.emod_nonneg tick (by omega)
  omega

theorem alignTickFloor_divisible (tick ts : Int) :
    alignTickFloor tick ts % ts = 0 := by
  unfold alignTickFloor
  have hq : ts * (tick / ts) + tick % ts = tick := Int.mul_ediv_add_emod tick ts
  have hsub : tick - tick % ts = ts * (tick / ts) := by omega
  rw [hsub, Int.mul_emod_right]

theorem alignTickCeil_ge (tick ts : Int) (hts : 0 < ts) :
    tick ≤ alignTickCeil tick ts := by
  unfold alignTickCeil
  have hlt : tick % ts < ts := Int.emod_lt_of_pos tick hts
  split <;> omega

theorem alignTickCeil_divisible (tick ts : Int) :
    alignTickCeil tick ts % ts = 0 := by
  unfold alignTickCeil
  split
  · assumption
  · have hq : ts * (tick / ts) + tick % ts = tick := Int.mul_ediv_add_emod tick ts
    have hadd : tick + (ts - tick % ts) = ts * (tick / ts + 1) := by
      rw [Int.mul_add, Int.mul_one]
      omega
    rw [hadd, Int.mul_emod_right]

theorem alignTickFloor_monotone (a b ts : Int) (hts : 0 < ts) (hab : a ≤ b) :
    alignTickFloor a ts ≤ alignTickFloor b ts := by
  unfold alignTickFloor
  have hqa : a - a % ts = ts * (a / ts) := by
    have := Int.mul_ediv_add_emod a ts; omega
  have hqb : b - b % ts = ts * (b / ts) := by
    have := Int.mul_ediv_add_emod b ts; omega
  rw [hqa, hqb]
  have hdiv : a / ts ≤ b / ts := Int.ediv_le_ediv hts hab
  exact Int.mul_le_mul_of_nonneg_left hdiv (by omega)

theorem alignTickCeil_monotone (a b ts : Int) (hts : 0 < ts) (hab : a ≤ b) :
    alignTickCeil a ts ≤ alignTickCeil b ts := by
  unfold alignTickCeil
  have hqa : ts * (a / ts) + a % ts = a := Int.mul_ediv_add_emod a ts
  have hqb : ts * (b / ts) + b % ts = b := Int.mul_ediv_add_emod b ts
  have ha0 : 0 ≤ a % ts := Int.emod_nonneg a (by omega)
  have haLt : a % ts < ts := Int.emod_lt_of_pos a hts
  have hb0 : 0 ≤ b % ts := Int.emod_nonneg b (by omega)
  have hbLt : b % ts < ts := Int.emod_lt_of_pos b hts
  have hdiv : a / ts ≤ b / ts := Int.ediv_le_ediv hts hab
  split
  · split
    · omega
    · have hmul : ts * (a / ts) ≤ ts * (b / ts) :=
        Int.mul_le_mul_of_nonneg_left hdiv (by omega)
      omega
  · split
    · by_cases hlt : a / ts < b / ts
      · have hmul : ts * (a / ts + 1) ≤ ts * (b / ts) :=
          Int.mul_le_mul_of_nonneg_left (by omega) (by omega)
        rw [Int.mul_add, Int.mul_one] at hmul
        omega
      · have heq : a / ts = b / ts := by omega
        rw [heq] at hqa
        omega
    · have hmul : ts * (a / ts) ≤ ts * (b / ts) :=
        Int.mul_le_mul_of_nonneg_left hdiv (by omega)
      omega

theorem clampInt_monotone (x y lo hi : Int) (hxy : x ≤ y) :
    clampInt x lo hi ≤ clampInt y lo hi := by
  unfold clampInt
  omega

private theorem min_max_aligned_span (ts : Int) (htsLo : 1 ≤ ts) (htsHi : ts ≤ 32768) :
    alignTickCeil MIN_TICK_INDEX ts + ts ≤ alignTickFloor MAX_TICK_INDEX ts := by
  have hts : 0 < ts := by omega
  have h1 : alignTickCeil MIN_TICK_INDEX ts < MIN_TICK_INDEX + ts := by
    unfold alignTickCeil
    have h0 : 0 ≤ MIN_TICK_INDEX % ts := Int.emod_nonneg _ (by omega)
    split <;> omega
  have h2 : MAX_TICK_INDEX - ts < alignTickFloor MAX_TICK_INDEX ts := by
    unfold alignTickFloor
    have hlt : MAX_TICK_INDEX % ts < ts := Int.emod_lt_of_pos _ hts
    omega
  change alignTickCeil (-443636) ts + ts ≤ alignTickFloor 443636 ts
  unfold MIN_TICK_INDEX at h1
  unfold MAX_TICK_INDEX at h2
  omega

/-! ### Core `compute_floor_anchored_range` Structural & Monotonicity Theorems -/

/-- **THEOREM 1 (Tick Alignment, Ordering & Bounds Safety)**:
    For ANY Orca Whirlpool tick spacing `1 <= ts <= 32768`, `lowerWidth > 0`, `upperWidth > 0`,
    and ANY `(floorTick, spotTick)`, `computeFloorAnchoredRange` ALWAYS outputs a valid,
    non-empty, `ts`-aligned range `[tl, tu]` strictly inside `[MIN_TICK_INDEX, MAX_TICK_INDEX]`. -/
theorem computeFloorAnchoredRange_valid
    (floorTick spotTick lowerWidth upperWidth ts : Int)
    (floorHardBound torosolIsA : Bool)
    (htsLo : 1 ≤ ts) (htsHi : ts ≤ 32768)
    (hlw : 0 < lowerWidth) (huw : 0 < upperWidth) :
    let (tl, tu) := computeFloorAnchoredRange floorTick spotTick lowerWidth upperWidth ts
        floorHardBound torosolIsA
    tl < tu ∧
    tl % ts = 0 ∧
    tu % ts = 0 ∧
    MIN_TICK_INDEX ≤ tl ∧
    tu ≤ MAX_TICK_INDEX := by
  have hts : 0 < ts := by omega
  have hminGe : MIN_TICK_INDEX ≤ alignTickCeil MIN_TICK_INDEX ts := alignTickCeil_ge _ _ hts
  have hmaxLe : alignTickFloor MAX_TICK_INDEX ts ≤ MAX_TICK_INDEX := alignTickFloor_le _ _ hts
  have hminDiv : alignTickCeil MIN_TICK_INDEX ts % ts = 0 := alignTickCeil_divisible _ _
  have hmaxDiv : alignTickFloor MAX_TICK_INDEX ts % ts = 0 := alignTickFloor_divisible _ _
  have hspan : alignTickCeil MIN_TICK_INDEX ts + ts ≤ alignTickFloor MAX_TICK_INDEX ts :=
    min_max_aligned_span ts htsLo htsHi
  unfold computeFloorAnchoredRange
  dsimp only
  let center := if floorHardBound then (if torosolIsA then min spotTick floorTick else max spotTick floorTick) else floorTick
  let minA := alignTickCeil MIN_TICK_INDEX ts
  let maxA := alignTickFloor MAX_TICK_INDEX ts
  let tl0 := clampInt (alignTickFloor (center - lowerWidth) ts) minA (maxA - ts)
  let tu0 := clampInt (alignTickCeil (center + upperWidth) ts) (minA + ts) maxA
  have htl0Div : tl0 % ts = 0 := by
    have hfl := alignTickFloor_divisible (center - lowerWidth) ts
    have hmaxSub : (maxA - ts) % ts = 0 := by
      have h1 : (maxA - ts) = maxA + (-1) * ts := by omega
      rw [h1, Int.add_mul_emod_self_right]; exact hmaxDiv
    dsimp only [tl0, clampInt]
    by_cases h1 : alignTickFloor (center - lowerWidth) ts ≤ maxA - ts
    · rw [Int.min_eq_left h1]
      by_cases h2 : minA ≤ alignTickFloor (center - lowerWidth) ts
      · rw [Int.max_eq_right h2]; exact hfl
      · rw [Int.max_eq_left (by omega)]; exact hminDiv
    · rw [Int.min_eq_right (by omega)]
      rw [Int.max_eq_right (by omega)]; exact hmaxSub
  have htu0Div : tu0 % ts = 0 := by
    have hcl := alignTickCeil_divisible (center + upperWidth) ts
    have hminAdd : (minA + ts) % ts = 0 := by
      have h1 : (minA + ts) = minA + 1 * ts := by omega
      rw [h1, Int.add_mul_emod_self_right]; exact hminDiv
    dsimp only [tu0, clampInt]
    by_cases h1 : alignTickCeil (center + upperWidth) ts ≤ maxA
    · rw [Int.min_eq_left h1]
      by_cases h2 : minA + ts ≤ alignTickCeil (center + upperWidth) ts
      · rw [Int.max_eq_right h2]; exact hcl
      · rw [Int.max_eq_left (by omega)]; exact hminAdd
    · rw [Int.min_eq_right (by omega)]
      rw [Int.max_eq_right (by omega)]; exact hmaxDiv
  have htl0Range : minA ≤ tl0 ∧ tl0 ≤ maxA - ts := by
    dsimp only [tl0, clampInt]; omega
  have htu0Range : minA + ts ≤ tu0 ∧ tu0 ≤ maxA := by
    dsimp only [tu0, clampInt]; omega
  have hstrict : tl0 < tu0 := by
    have hflLe : alignTickFloor (center - lowerWidth) ts ≤ center - lowerWidth :=
      alignTickFloor_le _ _ hts
    have hclGe : center + upperWidth ≤ alignTickCeil (center + upperWidth) ts :=
      alignTickCeil_ge _ _ hts
    dsimp only [tl0, tu0, clampInt]
    omega
  have hnotGe : ¬ (tl0 ≥ tu0) := by omega
  change (if tl0 ≥ tu0 then (max (tu0 - ts) minA, min (max (tu0 - ts) minA + ts) maxA) else (tl0, tu0)).1 <
      (if tl0 ≥ tu0 then (max (tu0 - ts) minA, min (max (tu0 - ts) minA + ts) maxA) else (tl0, tu0)).2 ∧
    (if tl0 ≥ tu0 then (max (tu0 - ts) minA, min (max (tu0 - ts) minA + ts) maxA) else (tl0, tu0)).1 % ts = 0 ∧
    (if tl0 ≥ tu0 then (max (tu0 - ts) minA, min (max (tu0 - ts) minA + ts) maxA) else (tl0, tu0)).2 % ts = 0 ∧
    MIN_TICK_INDEX ≤ (if tl0 ≥ tu0 then (max (tu0 - ts) minA, min (max (tu0 - ts) minA + ts) maxA) else (tl0, tu0)).1 ∧
    (if tl0 ≥ tu0 then (max (tu0 - ts) minA, min (max (tu0 - ts) minA + ts) maxA) else (tl0, tu0)).2 ≤ MAX_TICK_INDEX
  simp only [hnotGe, ↓reduceIte]
  exact ⟨hstrict, htl0Div, htu0Div, by omega, by omega⟩

/-- **THEOREM 2 (Range Monotonicity in Floor Tick)**:
    Holding `spotTick`, `lowerWidth > 0`, `upperWidth > 0`, `ts in [1, 32768]`,
    `floorHardBound`, and `torosolIsA` fixed, if `floor1 <= floor2` then
    BOTH endpoints `(tl, tu)` move monotonically: `tl1 <= tl2 ∧ tu1 <= tu2`! -/
theorem computeFloorAnchoredRange_monotone_in_floor
    (floor1 floor2 spotTick lowerWidth upperWidth ts : Int)
    (floorHardBound torosolIsA : Bool)
    (htsLo : 1 ≤ ts) (htsHi : ts ≤ 32768)
    (hlw : 0 < lowerWidth) (huw : 0 < upperWidth)
    (hf : floor1 ≤ floor2) :
    let (tl1, tu1) := computeFloorAnchoredRange floor1 spotTick lowerWidth upperWidth ts
        floorHardBound torosolIsA
    let (tl2, tu2) := computeFloorAnchoredRange floor2 spotTick lowerWidth upperWidth ts
        floorHardBound torosolIsA
    tl1 ≤ tl2 ∧ tu1 ≤ tu2 := by
  have hts : 0 < ts := by omega
  have hspan : alignTickCeil MIN_TICK_INDEX ts + ts ≤ alignTickFloor MAX_TICK_INDEX ts :=
    min_max_aligned_span ts htsLo htsHi
  unfold computeFloorAnchoredRange
  dsimp only
  let c1 := if floorHardBound then (if torosolIsA then min spotTick floor1 else max spotTick floor1) else floor1
  let c2 := if floorHardBound then (if torosolIsA then min spotTick floor2 else max spotTick floor2) else floor2
  have hcLe : c1 ≤ c2 := by
    dsimp only [c1, c2]
    cases floorHardBound <;> cases torosolIsA <;> simp <;> omega
  let minA := alignTickCeil MIN_TICK_INDEX ts
  let maxA := alignTickFloor MAX_TICK_INDEX ts
  let tl1 := clampInt (alignTickFloor (c1 - lowerWidth) ts) minA (maxA - ts)
  let tu1 := clampInt (alignTickCeil (c1 + upperWidth) ts) (minA + ts) maxA
  let tl2 := clampInt (alignTickFloor (c2 - lowerWidth) ts) minA (maxA - ts)
  let tu2 := clampInt (alignTickCeil (c2 + upperWidth) ts) (minA + ts) maxA
  have hstrict1 : ¬ (tl1 ≥ tu1) := by
    have hflLe := alignTickFloor_le (c1 - lowerWidth) ts hts
    have hclGe := alignTickCeil_ge (c1 + upperWidth) ts hts
    dsimp only [tl1, tu1, clampInt]; omega
  have hstrict2 : ¬ (tl2 ≥ tu2) := by
    have hflLe := alignTickFloor_le (c2 - lowerWidth) ts hts
    have hclGe := alignTickCeil_ge (c2 + upperWidth) ts hts
    dsimp only [tl2, tu2, clampInt]; omega
  change (if tl1 ≥ tu1 then (max (tu1 - ts) minA, min (max (tu1 - ts) minA + ts) maxA) else (tl1, tu1)).1 ≤
      (if tl2 ≥ tu2 then (max (tu2 - ts) minA, min (max (tu2 - ts) minA + ts) maxA) else (tl2, tu2)).1 ∧
    (if tl1 ≥ tu1 then (max (tu1 - ts) minA, min (max (tu1 - ts) minA + ts) maxA) else (tl1, tu1)).2 ≤
      (if tl2 ≥ tu2 then (max (tu2 - ts) minA, min (max (tu2 - ts) minA + ts) maxA) else (tl2, tu2)).2
  simp only [hstrict1, hstrict2, ↓reduceIte]
  exact ⟨clampInt_monotone _ _ _ _ (alignTickFloor_monotone _ _ ts hts (by omega)),
         clampInt_monotone _ _ _ _ (alignTickCeil_monotone _ _ ts hts (by omega))⟩

/-- **THEOREM 3 (Floor-Hard-Bound Protection Invariant)**:
    When `floorHardBound = true`:
    - If `torosolIsA = false`, any sub-floor spot (`spotTick <= floorTick`) pins the range to `floorTick`.
    - If `torosolIsA = true`, any sub-floor spot (`floorTick <= spotTick`) pins the range to `floorTick`. -/
theorem floor_hard_bound_blocks_subfloor_chase
    (floorTick spotTick lowerWidth upperWidth ts : Int) :
    (spotTick ≤ floorTick →
      computeFloorAnchoredRange floorTick spotTick lowerWidth upperWidth ts true false =
      computeFloorAnchoredRange floorTick floorTick lowerWidth upperWidth ts true false) ∧
    (floorTick ≤ spotTick →
      computeFloorAnchoredRange floorTick spotTick lowerWidth upperWidth ts true true =
      computeFloorAnchoredRange floorTick floorTick lowerWidth upperWidth ts true true) := by
  constructor
  · intro h
    unfold computeFloorAnchoredRange
    have h1 : max spotTick floorTick = floorTick := by omega
    have h2 : max floorTick floorTick = floorTick := by omega
    simp [h1, h2]
  · intro h
    unfold computeFloorAnchoredRange
    have h1 : min spotTick floorTick = floorTick := by omega
    have h2 : min floorTick floorTick = floorTick := by omega
    simp [h1, h2]

/-- **THEOREM 4 (Strict Range-Change Gate Prevents No-Op Churn)**:
    Whenever `requireRangeChanged = true` (as in `handle_rebalance_range` `liq_manager.rs:4483`
    and `packages/toro-keeper/src/planner.ts:2056`), any call where
    `(newTl, newTu) == (oldTl, oldTu)` is STRICTLY REJECTED (`prepareRangeMoveGate = false`). -/
theorem requireRangeChanged_rejects_noop
    (spotTick oldTl oldTu hysteresis : Int) :
    prepareRangeMoveGate spotTick oldTl oldTu oldTl oldTu hysteresis true = false := by
  unfold prepareRangeMoveGate
  simp

/-- **THEOREM 5 (MACHINE-CHECKED COUNTEREXAMPLE: On-Chain `handle_recenter_to_floor` No-Op Churn Bug!)**:
    On live mainnet `DnNSoB1K` (`toroUSDC/toroSOL`, exact values from `twap_recenter_guard.test.ts:573-606`):
    - `oldTl = 17696`, `oldTu = 17960`, `floorTick = 17828`, `spotTick = 18738` (OOR!),
    - `lowerWidth = 128`, `upperWidth = 128`, `ts = 8`, `hysteresis = 16`, `floorHardBound = false`, `torosolIsA = true`.
    1. `computeFloorAnchoredRange` returns `(17696, 17960) == (oldTl, oldTu)` (ZERO range change!).
    2. With `requireRangeChanged = true` (keeper `planner.ts:2056` and `rebalance_range` `disc 22`),
       the gate REJECTS (`false`).
    3. With `requireRangeChanged = false` (LIVE ON-CHAIN `handle_recenter_to_floor` `disc 23`,
       `programs/toro-protocol/src/liq_manager.rs:4746`!), the permissionless gate **PASSES (`true`)**!
       This allows any external griefer to repeatedly invoke permissionless `disc 23` every cooldown
       (`min_crank_cooldown_secs`), forcing full `decrease_liquidity_v2 -> close -> open -> increase_liquidity_v2`
       on the IDENTICAL `[17696, 17960]` range and bleeding 2x Token-2022 transfer fee per cooldown.
    Exact 1-line fix: set `require_range_changed: true` at `liq_manager.rs:4746`! -/
theorem recenter_to_floor_noop_churn_counterexample :
    let (newTl, newTu) := computeFloorAnchoredRange 17828 18738 128 128 8 false true
    newTl = 17696 ∧ newTu = 17960 ∧
    prepareRangeMoveGate 18738 17696 17960 newTl newTu 16 true = false ∧
    prepareRangeMoveGate 18738 17696 17960 newTl newTu 16 false = true := by
  decide

end ToroFormal.RecenterMonotonicity
