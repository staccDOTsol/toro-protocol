/-
  ToroFormal.TwapDeviation
  Machine-checked formal verification of toro_protocol v2.2 TWAP ring math
  and spot-vs-TWAP deviation gate (`dev_bps <= max_spot_twap_dev_bps`).

  Matches bit-for-bit:
  - `programs/toro-protocol/src/liq_manager.rs`:
      `price_delta_bps` (lines 1964-1981),
      `PairTwapRing::record` (lines 273-328),
      `verify_spot_vs_twap_guard` (lines 2328-2345)
  - `packages/toro-keeper/src/discovery.ts`:
      `computeSqrtPriceDeltaBps` (lines 677-692)
  - `crates/toro-common/src/math.rs`:
      `abs_delta_bps_u128` (lines 165-182)

  Zero `sorry`, zero custom axioms, pure Lean 4 kernel proofs.
-/

namespace ToroFormal.TwapDeviation

abbrev BPS_DENOM : Nat := 10000
abbrev U128_MOD : Nat := 2 ^ 128
abbrev U128_MAX : Nat := 2 ^ 128 - 1
abbrev MIN_OBSERVATION_SPACING_SECS : Nat := 15
abbrev MIN_SQRT_PRICE_X64 : Nat := 4295048016
abbrev MAX_SQRT_PRICE_X64 : Nat := 79226673515401279992447579061

/-- Structurally recursive bit-length (`128 - hi.leading_zeros()` for any `hi < 2^128`),
    kernel-reducible with zero well-founded overhead. -/
def bitLenFuel : Nat → Nat → Nat
  | 0, _ => 0
  | _, 0 => 0
  | fuel + 1, n => bitLenFuel fuel (n / 2) + 1

/-- Exact `u128` bit-length (`0` for `0`, exact `floor(log2 n) + 1` for `0 < n < 2^128`). -/
def bitLen128 (n : Nat) : Nat :=
  bitLenFuel 128 n

theorem bitLenFuel_spec : ∀ fuel n : Nat, n < 2 ^ fuel →
    (n = 0 → bitLenFuel fuel n = 0) ∧
    (0 < n → 2 ^ (bitLenFuel fuel n - 1) ≤ n ∧ n < 2 ^ (bitLenFuel fuel n))
  | 0, n, hlt => by
    have hz : n = 0 := by simp at hlt; omega
    subst hz
    exact ⟨fun _ => rfl, fun h => by omega⟩
  | fuel + 1, 0, _ => ⟨fun _ => rfl, fun h => by omega⟩
  | fuel + 1, n + 1, hlt => by
    have hdivLt : (n + 1) / 2 < 2 ^ fuel := by
      have hp : 2 ^ (fuel + 1) = 2 ^ fuel * 2 := Nat.pow_succ 2 fuel
      omega
    have ⟨ih0, ihPos⟩ := bitLenFuel_spec fuel ((n + 1) / 2) hdivLt
    refine ⟨fun h => by omega, fun _ => ?_⟩
    simp only [bitLenFuel]
    by_cases hd0 : (n + 1) / 2 = 0
    · have hn0 : n = 0 := by omega
      subst hn0
      rw [ih0 rfl]
      decide
    · have ⟨hlo, hhi⟩ := ihPos (by omega)
      have hblPos : 1 ≤ bitLenFuel fuel ((n + 1) / 2) := by
        cases hb : bitLenFuel fuel ((n + 1) / 2) with
        | zero => rw [hb] at hhi; omega
        | succ _ => omega
      have hsub : bitLenFuel fuel ((n + 1) / 2) + 1 - 1 = (bitLenFuel fuel ((n + 1) / 2) - 1) + 1 := by
        omega
      rw [hsub, Nat.pow_succ, Nat.pow_succ]
      omega

theorem shift_reduces_below_2p56 (hi : Nat) (hpos : 0 < hi) (hlt128 : hi < U128_MOD) :
    hi / 2 ^ (bitLen128 hi - 56) < 2 ^ 56 := by
  have ⟨_, hhi⟩ := (bitLenFuel_spec 128 hi hlt128).2 hpos
  unfold bitLen128
  by_cases hle : bitLenFuel 128 hi ≤ 56
  · have hsub : bitLenFuel 128 hi - 56 = 0 := by omega
    rw [hsub, Nat.pow_zero, Nat.div_one]
    have hpow : 2 ^ bitLenFuel 128 hi ≤ 2 ^ 56 := Nat.pow_le_pow_right (by decide) hle
    exact Nat.lt_of_lt_of_le hhi hpow
  · have hsum : (bitLenFuel 128 hi - 56) + 56 = bitLenFuel 128 hi := by omega
    rw [Nat.div_lt_iff_lt_mul (Nat.two_pow_pos _)]
    rw [← Nat.pow_add, Nat.add_comm 56, hsum]
    exact hhi

/-- Exact mirror of `liq_manager.rs::price_delta_bps(sp1, sp2)` (lines 1964-1981). -/
def priceDeltaBps (sp1 sp2 : Nat) : Nat :=
  if sp1 = 0 ∨ sp2 = 0 ∨ sp1 = sp2 then 0
  else
    let hi := if sp2 > sp1 then sp2 else sp1
    let lo := if sp2 > sp1 then sp1 else sp2
    let shift := bitLen128 hi - 56
    let h := hi / 2 ^ shift
    let l := max (lo / 2 ^ shift) 1
    let h2 := h * h
    let l2 := l * l
    if h2 ≤ l2 then 0
    else ((h2 - l2) * BPS_DENOM) / l2

/-- **THEOREM 1 (Shift-Normalization Zero-Overflow Guarantee for `price_delta_bps`)**:
    For EVERY `0 < hi < 2^128` and `lo <= hi`, after normalizing by `shift = bitLen128 hi - 56`:
    - `h < 2^56`
    - `h^2 < 2^112`
    - `l^2 < 2^112`
    - `(h^2 - l^2) * 10_000 < 2^126 <= U128_MAX` (`h * h` NEVER overflows `u128` and
      `diff.saturating_mul(10_000)` NEVER saturates!). -/
theorem priceDeltaBps_zero_overflow (hi lo : Nat)
    (hhi : 0 < hi) (hlt128 : hi < U128_MOD) (hle : lo ≤ hi) :
    let shift := bitLen128 hi - 56
    let h := hi / 2 ^ shift
    let l := max (lo / 2 ^ shift) 1
    h < 2 ^ 56 ∧
    h * h < 2 ^ 112 ∧
    l * l < 2 ^ 112 ∧
    (h * h - l * l) * BPS_DENOM < 2 ^ 126 ∧
    (h * h - l * l) * BPS_DENOM ≤ U128_MAX := by
  dsimp only
  have hhLt : hi / 2 ^ (bitLen128 hi - 56) < 2 ^ 56 := shift_reduces_below_2p56 hi hhi hlt128
  have hlLt : max (lo / 2 ^ (bitLen128 hi - 56)) 1 < 2 ^ 56 := by
    have hdiv : lo / 2 ^ (bitLen128 hi - 56) ≤ hi / 2 ^ (bitLen128 hi - 56) := Nat.div_le_div_right hle
    have h1 : 1 < 2 ^ 56 := Nat.one_lt_two_pow (by decide)
    omega
  have hsqBound : ∀ x : Nat, x < 2 ^ 56 → x * x < 2 ^ 112 := by
    intro x hx
    have h1 : x * x < 2 ^ 56 * 2 ^ 56 := Nat.mul_lt_mul'' hx hx
    rw [← Nat.pow_add] at h1
    exact h1
  have hh2 : (hi / 2 ^ (bitLen128 hi - 56)) * (hi / 2 ^ (bitLen128 hi - 56)) < 2 ^ 112 := hsqBound _ hhLt
  have hl2 : max (lo / 2 ^ (bitLen128 hi - 56)) 1 * max (lo / 2 ^ (bitLen128 hi - 56)) 1 < 2 ^ 112 := hsqBound _ hlLt
  have hprod : (hi / 2 ^ (bitLen128 hi - 56) * (hi / 2 ^ (bitLen128 hi - 56)) -
      max (lo / 2 ^ (bitLen128 hi - 56)) 1 * max (lo / 2 ^ (bitLen128 hi - 56)) 1) * BPS_DENOM < 2 ^ 126 := by
    have hdiff : hi / 2 ^ (bitLen128 hi - 56) * (hi / 2 ^ (bitLen128 hi - 56)) -
        max (lo / 2 ^ (bitLen128 hi - 56)) 1 * max (lo / 2 ^ (bitLen128 hi - 56)) 1 < 2 ^ 112 := by omega
    have hbps : BPS_DENOM < 2 ^ 14 := by decide
    have hmul : (hi / 2 ^ (bitLen128 hi - 56) * (hi / 2 ^ (bitLen128 hi - 56)) -
        max (lo / 2 ^ (bitLen128 hi - 56)) 1 * max (lo / 2 ^ (bitLen128 hi - 56)) 1) * BPS_DENOM <
        2 ^ 112 * 2 ^ 14 := Nat.mul_lt_mul'' hdiff hbps
    rw [← Nat.pow_add] at hmul
    exact hmul
  have hu128 : 2 ^ 126 ≤ U128_MAX := by
    have hpow : 2 ^ 126 < 2 ^ 128 := Nat.pow_lt_pow_right (by decide) (by decide)
    unfold U128_MAX
    omega
  exact ⟨hhLt, hh2, hl2, hprod, Nat.le_trans (Nat.le_of_lt hprod) hu128⟩

/-- **THEOREM 2 (Symmetry & Identity of `price_delta_bps`)**:
    `priceDeltaBps sp1 sp2 = priceDeltaBps sp2 sp1` and `priceDeltaBps sp sp = 0`. -/
theorem priceDeltaBps_self (sp : Nat) : priceDeltaBps sp sp = 0 := by
  unfold priceDeltaBps
  simp

theorem priceDeltaBps_symm (sp1 sp2 : Nat) : priceDeltaBps sp1 sp2 = priceDeltaBps sp2 sp1 := by
  unfold priceDeltaBps
  dsimp only
  by_cases h1 : sp1 = 0
  · subst h1; simp
  by_cases h2 : sp2 = 0
  · subst h2; simp
  by_cases heq : sp1 = sp2
  · subst heq; simp
  have hcond1 : ¬ (sp1 = 0 ∨ sp2 = 0 ∨ sp1 = sp2) := by omega
  have hcond2 : ¬ (sp2 = 0 ∨ sp1 = 0 ∨ sp2 = sp1) := by omega
  simp only [hcond1, hcond2, ↓reduceIte]
  by_cases hgt : sp2 > sp1
  · have hngt : ¬ (sp1 > sp2) := by omega
    simp only [hgt, hngt, ↓reduceIte]
  · have hgt' : sp1 > sp2 := by omega
    simp only [hgt, hgt', ↓reduceIte]

/-- **THEOREM 3 (Live Mainnet `DnNSoB1K` Exact Deviation Witness `#1069`)**:
    For exact live mainnet sqrtPrices `STALE_SP = 43_389_971_018_360_448_405` and
    `LIVE_SPOT_SP = 47_077_304_990_750_605_312`, `priceDeltaBps` equals EXACTLY `1771 bps`
    in both directions, strictly exceeding the `500 bps` TWAP gate (`Custom: 6032`). -/
theorem live_DnNSoB1K_dev_bps_exact :
    priceDeltaBps 43389971018360448405 47077304990750605312 = 1771 ∧
    priceDeltaBps 47077304990750605312 43389971018360448405 = 1771 ∧
    priceDeltaBps 43389971018360448405 47077304990750605312 > 500 := by
  decide

/-- **THEOREM 4 (Zero-Argument Edge Case Divergence: Rust `price_delta_bps` vs TS `computeSqrtPriceDeltaBps`)**:
    In Rust `liq_manager.rs:1965`, `price_delta_bps(ref_sp, 0) = 0`.
    On-chain this relies on Whirlpool's invariant `wp.sqrt_price >= MIN_SQRT_PRICE_X64 > 0`
    (whereas `discovery.ts:678` defensively returns `+Infinity` when either argument is `<= 0`). -/
theorem priceDeltaBps_zero_spot_returns_zero (refSp : Nat) :
    priceDeltaBps refSp 0 = 0 := by
  unfold priceDeltaBps
  simp

/-! ### Lag-Integrated TWAP Ring Anti-Flash-Loan Model (`PairTwapRing::record`) -/

structure TwapState where
  lastPriceX64  : Nat
  lastTimestamp : Nat
  lastSlot      : Nat
  cumPriceX64   : Nat
  count         : Nat
  deriving Repr, DecidableEq

/-- Exact mirror of `PairTwapRing::record` lag-integration step (lines 273-328).
    Integrates `held_price * dt` where `held_price = prev_price` (NOT incoming `new_price`!),
    so a single-slot flash manipulation gets ZERO weight in `cumPriceX64`! -/
def recordTwapStep (st : TwapState) (ts slot newPrice : Nat) : Bool × TwapState :=
  if st.count = 0 then
    (true, ⟨newPrice, ts, slot, 0, 1⟩)
  else if slot ≤ st.lastSlot ∨ ts ≤ st.lastTimestamp then
    (false, st)
  else
    let dt := ts - st.lastTimestamp
    if dt < MIN_OBSERVATION_SPACING_SECS then
      (false, st)
    else
      let heldPrice := if st.lastPriceX64 > 0 then st.lastPriceX64 else newPrice
      let newCum := (st.cumPriceX64 + heldPrice * dt) % U128_MOD
      let newCount := if st.count < 16 then st.count + 1 else st.count
      (true, ⟨newPrice, ts, slot, newCum, newCount⟩)

/-- **THEOREM 5 (Same-Slot & Sub-15s Anti-Manipulation No-Op)**:
    Whenever `count > 0` and either `slot <= lastSlot` or `ts - lastTimestamp < 15`,
    `recordTwapStep` returns `(false, st)` and mutates ZERO state. -/
theorem recordTwapStep_same_slot_or_fast_noop
    (st : TwapState) (ts slot newPrice : Nat)
    (hcnt : 0 < st.count)
    (hblock : slot ≤ st.lastSlot ∨ ts ≤ st.lastTimestamp ∨ ts - st.lastTimestamp < MIN_OBSERVATION_SPACING_SECS) :
    recordTwapStep st ts slot newPrice = (false, st) := by
  unfold recordTwapStep
  dsimp only
  have hnc : st.count ≠ 0 := by omega
  simp only [hnc, ↓reduceIte]
  rcases hblock with hslot | hts | hdt
  · have hcond : slot ≤ st.lastSlot ∨ ts ≤ st.lastTimestamp := Or.inl hslot
    simp only [hcond, ↓reduceIte]
  · have hcond : slot ≤ st.lastSlot ∨ ts ≤ st.lastTimestamp := Or.inr hts
    simp only [hcond, ↓reduceIte]
  · by_cases hcond : slot ≤ st.lastSlot ∨ ts ≤ st.lastTimestamp
    · simp only [hcond, ↓reduceIte]
    · simp only [hcond, ↓reduceIte, hdt]

/-- **THEOREM 6 (Single-Slot Flash-Loan Zero-Weight Immunity)**:
    Whenever `count > 0` and `st.lastPriceX64 > 0`, for ANY two attacker-manipulated
    spot prices `flashPrice1` and `flashPrice2` in the same incoming observation step,
    the updated cumulative TWAP integral `cumPriceX64` is IDENTICAL and independent of
    the incoming spot price! Thus a single-slot flash loan after an idle gap gets
    EXACTLY ZERO immediate weight in `twap_price_x64`. -/
theorem recordTwapStep_flash_loan_zero_immediate_weight
    (st : TwapState) (ts slot flashPrice1 flashPrice2 : Nat)
    (hcnt : 0 < st.count) (hprev : 0 < st.lastPriceX64) :
    (recordTwapStep st ts slot flashPrice1).2.cumPriceX64 =
    (recordTwapStep st ts slot flashPrice2).2.cumPriceX64 := by
  unfold recordTwapStep
  dsimp only
  have hnc : st.count ≠ 0 := by omega
  simp only [hnc, ↓reduceIte]
  by_cases hcond : slot ≤ st.lastSlot ∨ ts ≤ st.lastTimestamp
  · simp only [hcond, ↓reduceIte]
  · simp only [hcond, ↓reduceIte]
    by_cases hdt : ts - st.lastTimestamp < MIN_OBSERVATION_SPACING_SECS
    · simp only [hdt, ↓reduceIte]
    · simp only [hdt, ↓reduceIte, hprev]

/-- **THEOREM 7 (Exact 2-Step TWAP Warmup Convergence)**:
    If a stale ring at `stalePrice > 0` receives:
    - Step 1 at `(t1, s1)` with live price `livePrice > 0` (`dt1 >= 15`): integral integrates `stalePrice * dt1`
      and stamps `lastPriceX64 = livePrice`;
    - Step 2 at `(t2, s2)` with `dt2 = t2 - t1 >= 15` (`livePrice * dt2 < 2^128`) at `livePrice`:
      the wrapping difference `((cum2 + 2^128 - cum1) % 2^128) / dt2 = livePrice` EXACTLY,
      giving `priceDeltaBps(twap, livePrice) = 0 <= maxSpotTwapDevBps`! -/
theorem two_step_twap_warmup_exact
    (st0 : TwapState) (t1 s1 t2 s2 livePrice : Nat)
    (hcnt : 0 < st0.count) (hprev : 0 < st0.lastPriceX64) (hlive : 0 < livePrice)
    (hs1 : st0.lastSlot < s1) (ht1 : st0.lastTimestamp + MIN_OBSERVATION_SPACING_SECS ≤ t1)
    (hs2 : s1 < s2) (ht2 : t1 + MIN_OBSERVATION_SPACING_SECS ≤ t2)
    (hnoWrap : livePrice * (t2 - t1) < U128_MOD) :
    let (_, st1) := recordTwapStep st0 t1 s1 livePrice
    let (_, st2) := recordTwapStep st1 t2 s2 livePrice
    let dCum := (st2.cumPriceX64 + U128_MOD - st1.cumPriceX64) % U128_MOD
    dCum / (t2 - t1) = livePrice ∧ priceDeltaBps (dCum / (t2 - t1)) livePrice = 0 := by
  have hnc0 : st0.count ≠ 0 := by omega
  have hcond1 : ¬ (s1 ≤ st0.lastSlot ∨ t1 ≤ st0.lastTimestamp) := by
    unfold MIN_OBSERVATION_SPACING_SECS at ht1; omega
  have hdt1 : ¬ (t1 - st0.lastTimestamp < MIN_OBSERVATION_SPACING_SECS) := by
    unfold MIN_OBSERVATION_SPACING_SECS at ht1 ⊢; omega
  have hcnt1_pos : 0 < (if st0.count < 16 then st0.count + 1 else st0.count) := by
    split <;> omega
  have hnc1 : (if st0.count < 16 then st0.count + 1 else st0.count) ≠ 0 := by omega
  have hcond2 : ¬ (s2 ≤ s1 ∨ t2 ≤ t1) := by
    unfold MIN_OBSERVATION_SPACING_SECS at ht2; omega
  have hdt2 : ¬ (t2 - t1 < MIN_OBSERVATION_SPACING_SECS) := by
    unfold MIN_OBSERVATION_SPACING_SECS at ht2 ⊢; omega
  have hdt2_pos : 0 < t2 - t1 := by
    unfold MIN_OBSERVATION_SPACING_SECS at ht2; omega
  dsimp only
  unfold recordTwapStep
  dsimp only
  simp only [hnc0, hcond1, hdt1, hprev, hnc1, hcond2, hdt2, hlive, ↓reduceIte]
  let c1 := (st0.cumPriceX64 + st0.lastPriceX64 * (t1 - st0.lastTimestamp)) % U128_MOD
  let delta := livePrice * (t2 - t1)
  have hUpos : 0 < U128_MOD := Nat.two_pow_pos 128
  have hc1Lt : c1 < U128_MOD := Nat.mod_lt _ hUpos
  have hdCum : ((c1 + delta) % U128_MOD + U128_MOD - c1) % U128_MOD = delta := by
    by_cases hsum : c1 + delta < U128_MOD
    · rw [Nat.mod_eq_of_lt hsum]
      have : c1 + delta + U128_MOD - c1 = delta + U128_MOD := by omega
      rw [this, Nat.add_mod_right, Nat.mod_eq_of_lt hnoWrap]
    · have hmod : (c1 + delta) % U128_MOD = c1 + delta - U128_MOD := by
        have hlt2 : c1 + delta - U128_MOD < U128_MOD := by omega
        have heq : c1 + delta = (c1 + delta - U128_MOD) + U128_MOD := by omega
        conv => lhs; rw [heq]
        rw [Nat.add_mod_right, Nat.mod_eq_of_lt hlt2]
      rw [hmod]
      have : c1 + delta - U128_MOD + U128_MOD - c1 = delta := by omega
      rw [this, Nat.mod_eq_of_lt hnoWrap]
  change ((c1 + delta) % U128_MOD + U128_MOD - c1) % U128_MOD / (t2 - t1) = livePrice ∧
    priceDeltaBps (((c1 + delta) % U128_MOD + U128_MOD - c1) % U128_MOD / (t2 - t1)) livePrice = 0
  rw [hdCum]
  dsimp only [delta]
  rw [Nat.mul_div_cancel livePrice hdt2_pos]
  exact ⟨rfl, priceDeltaBps_self livePrice⟩

/-! ### Exact `abs_delta_bps_u128` Bounds (`toro-common/src/math.rs:165-182`) -/

def absDeltaBpsU128 (a b ref : Nat) : Nat :=
  if ref = 0 then 0
  else
    let diff := if a ≥ b then a - b else b - a
    if diff = 0 then 0
    else
      let bps :=
        if diff * BPS_DENOM ≤ U128_MAX then
          (diff * BPS_DENOM) / ref
        else
          let scaledRef := max (ref / BPS_DENOM) 1
          diff / scaledRef
      min bps BPS_DENOM

theorem absDeltaBpsU128_bounded (a b ref : Nat) :
    absDeltaBpsU128 a b ref ≤ BPS_DENOM := by
  unfold absDeltaBpsU128
  dsimp only
  by_cases hr : ref = 0
  · simp [hr]
  · simp only [hr, ↓reduceIte]
    by_cases hd : (if a ≥ b then a - b else b - a) = 0
    · simp [hd]
    · simp only [hd, ↓reduceIte]
      exact Nat.min_le_right _ _

theorem absDeltaBpsU128_self (a ref : Nat) :
    absDeltaBpsU128 a a ref = 0 := by
  unfold absDeltaBpsU128
  simp

theorem absDeltaBpsU128_symm (a b ref : Nat) :
    absDeltaBpsU128 a b ref = absDeltaBpsU128 b a ref := by
  unfold absDeltaBpsU128
  dsimp only
  by_cases hr : ref = 0
  · simp [hr]
  · simp only [hr, ↓reduceIte]
    have hdiff : (if a ≥ b then a - b else b - a) = (if b ≥ a then b - a else a - b) := by
      split <;> split <;> omega
    rw [hdiff]

end ToroFormal.TwapDeviation
