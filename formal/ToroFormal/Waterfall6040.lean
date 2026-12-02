/-
  ToroFormal.Waterfall6040
  Machine-checked formal verification of toro_protocol v2.2 60/40 burn/redeem
  fee waterfall conservation, anti-honeypot bounds, u64/u128 overflow safety,
  and strict NAV appreciation invariants.

  Matches bit-for-bit:
  - `crates/toro-common/src/math.rs`: `bps_mul_floor`, `bps_mul_ceil`, `compute_fee_waterfall`
  - `programs/toro-protocol/src/liq_manager.rs`: `compute_60_40_waterfall`

  Zero `sorry`, zero custom axioms, pure Lean 4 kernel proofs.
-/

namespace ToroFormal.Waterfall6040

abbrev BPS_DENOM : Nat := 10000
abbrev U64_MOD : Nat := 2 ^ 64
abbrev U64_MAX : Nat := 2 ^ 64 - 1
abbrev U128_MOD : Nat := 2 ^ 128
abbrev U128_MAX : Nat := 2 ^ 128 - 1

-- Hard anti-honeypot constants from crates/toro-common/src/math.rs
abbrev MAX_PROTOCOL_FEE_BPS : Nat := 5000
abbrev MAX_CRANK_TIP_BPS : Nat := 250
abbrev MAX_CREATOR_HARVEST_BPS : Nat := 2000
abbrev MIN_BURN_SHARE_BPS_COMMON : Nat := 5000
abbrev DEFAULT_BURN_SHARE_BPS : Nat := 6000
abbrev DEFAULT_ADD_LIQ_SHARE_BPS : Nat := 4000

-- Hard anti-honeypot constants from programs/toro-protocol/src/liq_manager.rs
abbrev MAX_PRE_SPLIT_BPS : Nat := 5000
abbrev MIN_BURN_SHARE_BPS_PAIR : Nat := 4000
abbrev MAX_BURN_SHARE_BPS_PAIR : Nat := 9000

/-- Exact floor BPS multiplication: `floor(amount * bps / 10_000)`. -/
def bpsMulFloor (amount bps : Nat) : Nat :=
  (amount * bps) / BPS_DENOM

/-- Exact ceiling BPS multiplication: `ceil(amount * bps / 10_000)`. -/
def bpsMulCeil (amount bps : Nat) : Nat :=
  if amount = 0 ∨ bps = 0 then 0
  else (amount * bps + (BPS_DENOM - 1)) / BPS_DENOM

/-- Exact `toro-common/src/math.rs::FeeWaterfall` struct. -/
structure FeeWaterfall where
  protocolFee  : Nat
  crankTip     : Nat
  creatorShare : Nat
  burnAmount   : Nat
  addLiqAmount : Nat
  deriving Repr, DecidableEq

/-- Exact mirror of `toro-common/src/math.rs::compute_fee_waterfall`.
    Rounding dust from the remainder split goes to `burnAmount`. -/
def computeFeeWaterfall
    (total protocolFeeBps crankTipBps creatorHarvestBps burnShareBps addLiqShareBps : Nat) :
    Option FeeWaterfall :=
  if protocolFeeBps > MAX_PROTOCOL_FEE_BPS
      ∨ crankTipBps > MAX_CRANK_TIP_BPS
      ∨ creatorHarvestBps > MAX_CREATOR_HARVEST_BPS then
    none
  else if protocolFeeBps + crankTipBps + creatorHarvestBps > BPS_DENOM then
    none
  else if burnShareBps + addLiqShareBps ≠ BPS_DENOM then
    none
  else if total = 0 then
    some ⟨0, 0, 0, 0, 0⟩
  else
    let protocolFee := bpsMulFloor total protocolFeeBps
    let crankTip := bpsMulFloor total crankTipBps
    let creatorShare := bpsMulFloor total creatorHarvestBps
    let deducted := protocolFee + crankTip + creatorShare
    if deducted > total then
      none
    else
      let remainder := total - deducted
      let addLiqAmount := bpsMulFloor remainder addLiqShareBps
      if addLiqAmount > remainder then
        none
      else
        let burnAmount := remainder - addLiqAmount
        some ⟨protocolFee, crankTip, creatorShare, burnAmount, addLiqAmount⟩

/-- Exact mirror of single-asset splitter inside `liq_manager.rs::compute_60_40_waterfall`.
    Rounding dust from the remainder split goes to `addLiqAmount`. -/
def computePairWaterfallOne
    (collected protocolFeeBps crankTipBps creatorHarvestBps burnBps : Nat) :
    Option FeeWaterfall :=
  if crankTipBps > MAX_CRANK_TIP_BPS
      ∨ creatorHarvestBps > MAX_CREATOR_HARVEST_BPS
      ∨ burnBps < MIN_BURN_SHARE_BPS_PAIR
      ∨ burnBps > MAX_BURN_SHARE_BPS_PAIR
      ∨ protocolFeeBps + crankTipBps + creatorHarvestBps > MAX_PRE_SPLIT_BPS then
    none
  else if collected = 0 then
    some ⟨0, 0, 0, 0, 0⟩
  else
    let proto := bpsMulFloor collected protocolFeeBps
    let tip := bpsMulFloor collected crankTipBps
    let creator := bpsMulFloor collected creatorHarvestBps
    let deducted := proto + tip + creator
    if deducted > collected then
      none
    else
      let rem := collected - deducted
      let burn := bpsMulFloor rem burnBps
      if burn > rem then
        none
      else
        let addLiq := rem - burn
        some ⟨proto, tip, creator, burn, addLiq⟩

/-! ### Helper Lemmas on Fixed-Point Arithmetic & Overflow Safety -/

private theorem pow2_14_gt_bps : BPS_DENOM < 2 ^ 14 := by decide

private theorem u64_mul_bps_lt_u128 : U64_MAX * BPS_DENOM + (BPS_DENOM - 1) ≤ U128_MAX := by
  have h1 : U64_MAX * BPS_DENOM + (BPS_DENOM - 1) < 2 ^ 64 * 2 ^ 14 := by
    have h64 : U64_MAX < 2 ^ 64 := Nat.sub_lt (Nat.two_pow_pos 64) (by decide)
    have hbps : BPS_DENOM < 2 ^ 14 := pow2_14_gt_bps
    have hmul : (U64_MAX + 1) * BPS_DENOM ≤ 2 ^ 64 * (2 ^ 14 - 1) :=
      Nat.mul_le_mul (by omega) (by omega)
    have hlt : 2 ^ 64 * (2 ^ 14 - 1) < 2 ^ 64 * 2 ^ 14 :=
      Nat.mul_lt_mul_of_pos_left (by decide) (Nat.two_pow_pos 64)
    have hdist : (U64_MAX + 1) * BPS_DENOM = U64_MAX * BPS_DENOM + BPS_DENOM := by
      rw [Nat.add_mul, Nat.one_mul]
    omega
  have hpow : 2 ^ 64 * 2 ^ 14 ≤ 2 ^ 128 := by
    rw [← Nat.pow_add]
    exact Nat.pow_le_pow_right (by decide) (by decide)
  have hpos : 0 < 2 ^ 128 := Nat.two_pow_pos 128
  unfold U128_MAX
  omega

theorem bpsMulFloor_le_self (amount bps : Nat) (hbps : bps ≤ BPS_DENOM) :
    bpsMulFloor amount bps ≤ amount := by
  unfold bpsMulFloor BPS_DENOM at *
  have hmul : amount * bps ≤ amount * 10000 := Nat.mul_le_mul_left amount hbps
  have hdiv : (amount * bps) / 10000 ≤ (amount * 10000) / 10000 :=
    Nat.div_le_div_right hmul
  rw [Nat.mul_div_cancel amount (by decide : 0 < 10000)] at hdiv
  exact hdiv

theorem bpsMulCeil_le_self (amount bps : Nat) (hbps : bps ≤ BPS_DENOM) :
    bpsMulCeil amount bps ≤ amount := by
  unfold bpsMulCeil
  split
  · exact Nat.zero_le _
  · have hmul : amount * bps + (BPS_DENOM - 1) ≤ amount * BPS_DENOM + (BPS_DENOM - 1) := by
      have := Nat.mul_le_mul_left amount hbps
      omega
    have hdiv : (amount * bps + (BPS_DENOM - 1)) / BPS_DENOM ≤
        (amount * BPS_DENOM + (BPS_DENOM - 1)) / BPS_DENOM :=
      Nat.div_le_div_right hmul
    have hcancel : (amount * BPS_DENOM + (BPS_DENOM - 1)) / BPS_DENOM = amount := by
      rw [Nat.mul_comm, Nat.mul_add_div (by decide : 0 < BPS_DENOM)]
      have : (BPS_DENOM - 1) / BPS_DENOM = 0 := by decide
      omega
    omega

theorem bpsMulFloor_u128_no_overflow (amount bps : Nat)
    (hamt : amount ≤ U64_MAX) (hbps : bps ≤ BPS_DENOM) :
    amount * bps ≤ U128_MAX ∧ bpsMulFloor amount bps ≤ U64_MAX := by
  constructor
  · have h1 : amount * bps ≤ U64_MAX * BPS_DENOM := Nat.mul_le_mul hamt hbps
    have h2 := u64_mul_bps_lt_u128
    omega
  · exact Nat.le_trans (bpsMulFloor_le_self amount bps hbps) hamt

theorem bpsMulCeil_u128_no_overflow (amount bps : Nat)
    (hamt : amount ≤ U64_MAX) (hbps : bps ≤ BPS_DENOM) :
    amount * bps + (BPS_DENOM - 1) ≤ U128_MAX ∧ bpsMulCeil amount bps ≤ U64_MAX := by
  constructor
  · have h1 : amount * bps ≤ U64_MAX * BPS_DENOM := Nat.mul_le_mul hamt hbps
    have h2 := u64_mul_bps_lt_u128
    omega
  · exact Nat.le_trans (bpsMulCeil_le_self amount bps hbps) hamt

theorem sum_three_bpsMulFloor_le (total a b c : Nat) (hsum : a + b + c ≤ BPS_DENOM) :
    bpsMulFloor total a + bpsMulFloor total b + bpsMulFloor total c ≤ total := by
  unfold bpsMulFloor BPS_DENOM at *
  have h1 : (total * a) / 10000 * 10000 ≤ total * a := Nat.div_mul_le_self _ _
  have h2 : (total * b) / 10000 * 10000 ≤ total * b := Nat.div_mul_le_self _ _
  have h3 : (total * c) / 10000 * 10000 ≤ total * c := Nat.div_mul_le_self _ _
  have hmul : total * (a + b + c) ≤ total * 10000 := Nat.mul_le_mul_left total hsum
  have hdist : total * a + total * b + total * c = total * (a + b + c) := by
    rw [Nat.mul_add, Nat.mul_add]
  have hsum12 : (total * a) / 10000 * 10000 + (total * b) / 10000 * 10000 +
      (total * c) / 10000 * 10000 ≤ total * a + total * b + total * c :=
    Nat.add_le_add (Nat.add_le_add h1 h2) h3
  have hcomb : ((total * a) / 10000 + (total * b) / 10000 + (total * c) / 10000) * 10000 ≤
      total * 10000 := by
    rw [Nat.add_mul, Nat.add_mul]
    exact Nat.le_trans hsum12 (by rw [hdist]; exact hmul)
  exact Nat.le_of_mul_le_mul_right hcomb (by decide : 0 < 10000)

/-! ### Core 60/40 Waterfall Conservation & Total-Function Theorems -/

/-- **THEOREM 1 (`compute_fee_waterfall` Exact Zero-Dust Conservation & Overflow-Freeness)**:
    For ANY valid anti-honeypot bps config (`protocol <= 5000`, `tip <= 250`,
    `creator <= 2000`, `protocol + tip + creator <= 10000`, `burn + addLiq == 10000`)
    and ANY `total`, `computeFeeWaterfall` NEVER fails (no underflow or overflow)
    and strictly conserves every single atom:
    `protocolFee + crankTip + creatorShare + burnAmount + addLiqAmount == total`,
    with rounding dust always favoring `burnAmount`. -/
theorem computeFeeWaterfall_total_and_conserves
    (total protoBps tipBps creatorBps burnBps addLiqBps : Nat)
    (hp : protoBps ≤ MAX_PROTOCOL_FEE_BPS)
    (ht : tipBps ≤ MAX_CRANK_TIP_BPS)
    (hc : creatorBps ≤ MAX_CREATOR_HARVEST_BPS)
    (htop : protoBps + tipBps + creatorBps ≤ BPS_DENOM)
    (hsplit : burnBps + addLiqBps = BPS_DENOM) :
    ∃ wf : FeeWaterfall,
      computeFeeWaterfall total protoBps tipBps creatorBps burnBps addLiqBps = some wf ∧
      wf.protocolFee + wf.crankTip + wf.creatorShare + wf.burnAmount + wf.addLiqAmount = total ∧
      wf.burnAmount ≥ bpsMulFloor (total - (wf.protocolFee + wf.crankTip + wf.creatorShare)) burnBps := by
  unfold computeFeeWaterfall
  dsimp only
  have hguard1 : ¬ (protoBps > MAX_PROTOCOL_FEE_BPS ∨ tipBps > MAX_CRANK_TIP_BPS ∨
      creatorBps > MAX_CREATOR_HARVEST_BPS) := by omega
  have hguard2 : ¬ (protoBps + tipBps + creatorBps > BPS_DENOM) := by omega
  have hguard3 : ¬ (burnBps + addLiqBps ≠ BPS_DENOM) := by omega
  simp only [hguard1, hguard2, hguard3, ↓reduceIte]
  by_cases hz : total = 0
  · subst hz
    refine ⟨⟨0, 0, 0, 0, 0⟩, by simp, rfl, ?_⟩
    simp [bpsMulFloor]
  · simp only [hz, ↓reduceIte]
    have hded : bpsMulFloor total protoBps + bpsMulFloor total tipBps +
        bpsMulFloor total creatorBps ≤ total :=
      sum_three_bpsMulFloor_le total protoBps tipBps creatorBps htop
    have hnded : ¬ (bpsMulFloor total protoBps + bpsMulFloor total tipBps +
        bpsMulFloor total creatorBps > total) := by omega
    simp only [hnded, ↓reduceIte]
    let rem := total - (bpsMulFloor total protoBps + bpsMulFloor total tipBps +
        bpsMulFloor total creatorBps)
    have haddLe : bpsMulFloor rem addLiqBps ≤ rem :=
      bpsMulFloor_le_self rem addLiqBps (by omega)
    have hnadd : ¬ (bpsMulFloor rem addLiqBps > rem) := by omega
    simp only [rem] at haddLe hnadd
    simp only [hnadd, ↓reduceIte]
    refine ⟨⟨bpsMulFloor total protoBps, bpsMulFloor total tipBps,
        bpsMulFloor total creatorBps, rem - bpsMulFloor rem addLiqBps,
        bpsMulFloor rem addLiqBps⟩, rfl, ?_, ?_⟩
    · dsimp only [rem]
      omega
    · dsimp only [rem]
      have hsum2 : bpsMulFloor rem burnBps + bpsMulFloor rem addLiqBps ≤ rem := by
        have h := sum_three_bpsMulFloor_le rem burnBps addLiqBps 0 (by omega)
        simp [bpsMulFloor] at h ⊢
        exact h
      dsimp only [rem] at hsum2
      omega

/-- **THEOREM 2 (`liq_manager::compute_60_40_waterfall` Exact Conservation & >= 50% Remainder Guarantee)**:
    For ANY valid ManagedPair bps config (`tip <= 250`, `creator <= 2000`, `4000 <= burn <= 9000`,
    `proto + tip + creator <= 5000`), `computePairWaterfallOne` NEVER fails, strictly conserves
    `proto + tip + creator + burn + addLiq == collected`, and guarantees at least `50%` of
    collected fees reach the `burn + addLiq` remainder. -/
theorem computePairWaterfallOne_total_and_conserves
    (collected protoBps tipBps creatorBps burnBps : Nat)
    (ht : tipBps ≤ MAX_CRANK_TIP_BPS)
    (hc : creatorBps ≤ MAX_CREATOR_HARVEST_BPS)
    (hblo : MIN_BURN_SHARE_BPS_PAIR ≤ burnBps)
    (hbhi : burnBps ≤ MAX_BURN_SHARE_BPS_PAIR)
    (hpre : protoBps + tipBps + creatorBps ≤ MAX_PRE_SPLIT_BPS) :
    ∃ wf : FeeWaterfall,
      computePairWaterfallOne collected protoBps tipBps creatorBps burnBps = some wf ∧
      wf.protocolFee + wf.crankTip + wf.creatorShare + wf.burnAmount + wf.addLiqAmount = collected ∧
      2 * (wf.burnAmount + wf.addLiqAmount) ≥ collected := by
  unfold computePairWaterfallOne
  dsimp only
  have hguard : ¬ (tipBps > MAX_CRANK_TIP_BPS ∨ creatorBps > MAX_CREATOR_HARVEST_BPS ∨
      burnBps < MIN_BURN_SHARE_BPS_PAIR ∨ burnBps > MAX_BURN_SHARE_BPS_PAIR ∨
      protoBps + tipBps + creatorBps > MAX_PRE_SPLIT_BPS) := by omega
  simp only [hguard, ↓reduceIte]
  by_cases hz : collected = 0
  · subst hz
    exact ⟨⟨0, 0, 0, 0, 0⟩, by simp, rfl, by decide⟩
  · simp only [hz, ↓reduceIte]
    have hdedHalf : 2 * (bpsMulFloor collected protoBps + bpsMulFloor collected tipBps +
        bpsMulFloor collected creatorBps) ≤ collected := by
      unfold bpsMulFloor BPS_DENOM MAX_PRE_SPLIT_BPS at *
      have h1 : (collected * protoBps) / 10000 * 10000 ≤ collected * protoBps := Nat.div_mul_le_self _ _
      have h2 : (collected * tipBps) / 10000 * 10000 ≤ collected * tipBps := Nat.div_mul_le_self _ _
      have h3 : (collected * creatorBps) / 10000 * 10000 ≤ collected * creatorBps := Nat.div_mul_le_self _ _
      have hmul : collected * (protoBps + tipBps + creatorBps) ≤ collected * 5000 :=
        Nat.mul_le_mul_left collected hpre
      have hdist : collected * protoBps + collected * tipBps + collected * creatorBps =
          collected * (protoBps + tipBps + creatorBps) := by
        rw [Nat.mul_add, Nat.mul_add]
      have hsum12 : (collected * protoBps) / 10000 * 10000 + (collected * tipBps) / 10000 * 10000 +
          (collected * creatorBps) / 10000 * 10000 ≤
          collected * protoBps + collected * tipBps + collected * creatorBps :=
        Nat.add_le_add (Nat.add_le_add h1 h2) h3
      have hstep : ((collected * protoBps) / 10000 + (collected * tipBps) / 10000 +
          (collected * creatorBps) / 10000) * 10000 ≤ collected * 5000 := by
        rw [Nat.add_mul, Nat.add_mul]
        exact Nat.le_trans hsum12 (by rw [hdist]; exact hmul)
      have hcomb : (2 * ((collected * protoBps) / 10000 + (collected * tipBps) / 10000 +
          (collected * creatorBps) / 10000)) * 10000 ≤ collected * 10000 := by
        rw [Nat.mul_assoc]
        have h2s : 2 * (((collected * protoBps) / 10000 + (collected * tipBps) / 10000 +
            (collected * creatorBps) / 10000) * 10000) ≤ 2 * (collected * 5000) :=
          Nat.mul_le_mul_left 2 hstep
        have h2c : 2 * (collected * 5000) = collected * 10000 := by omega
        exact Nat.le_trans h2s (Nat.le_of_eq h2c)
      exact Nat.le_of_mul_le_mul_right hcomb (by decide : 0 < 10000)
    have hnded : ¬ (bpsMulFloor collected protoBps + bpsMulFloor collected tipBps +
        bpsMulFloor collected creatorBps > collected) := by omega
    simp only [hnded, ↓reduceIte]
    let rem := collected - (bpsMulFloor collected protoBps + bpsMulFloor collected tipBps +
        bpsMulFloor collected creatorBps)
    have hburnLe : bpsMulFloor rem burnBps ≤ rem :=
      bpsMulFloor_le_self rem burnBps (Nat.le_trans hbhi (by decide))
    have hnburn : ¬ (bpsMulFloor rem burnBps > rem) := by omega
    simp only [rem] at hburnLe hnburn
    simp only [hnburn, ↓reduceIte]
    refine ⟨⟨bpsMulFloor collected protoBps, bpsMulFloor collected tipBps,
        bpsMulFloor collected creatorBps, bpsMulFloor rem burnBps,
        rem - bpsMulFloor rem burnBps⟩, rfl, ?_, ?_⟩ <;> (dsimp only [rem]; omega)

/-- **THEOREM 3 (Dust-Direction Divergence Witness Between `math.rs` and `liq_manager.rs`)**:
    When `total = 1` atom with `0` top fees and `60/40` split (`burn = 6000`, `addLiq = 4000`),
    `toro-common::compute_fee_waterfall` assigns the 1 rounding atom to `burnAmount = 1`,
    whereas `liq_manager::compute_60_40_waterfall` assigns it to `addLiqAmount = 1` (`burnAmount = 0`).
    Both conserve `burn + addLiq == 1` with zero atom leak. -/
theorem waterfall_dust_direction_divergence :
    computeFeeWaterfall 1 0 0 0 6000 4000 = some ⟨0, 0, 0, 1, 0⟩ ∧
    computePairWaterfallOne 1 0 0 0 6000 = some ⟨0, 0, 0, 0, 1⟩ := by
  decide

/-- **THEOREM 4 (60/40 Burn + Redeem Strict NAV Appreciation for StakePool / WrapVault)**:
    Given backing `E > 0`, supply `S > 0`, and harvested tokens split into `burn + redeem < S`
    with `burn > 0`, where `redeem` withdraws at most its pro-rata floor share
    `redeemedSol <= floor(redeem * E / S)`, the post-crank backing ratio strictly increases:
    `(E - redeemedSol) * S > E * (S - burn - redeem)`. -/
theorem burn_and_redeem_strictly_lifts_nav
    (E S burn redeem redeemedSol : Nat)
    (hE : 0 < E) (hS : burn + redeem < S) (hburn : 0 < burn)
    (hred : redeemedSol ≤ (redeem * E) / S) :
    (E - redeemedSol) * S > E * (S - burn - redeem) := by
  have hSpos : 0 < S := by omega
  have hmul : redeemedSol * S ≤ redeem * E := by
    have h1 : redeemedSol * S ≤ ((redeem * E) / S) * S := Nat.mul_le_mul_right S hred
    have h2 : ((redeem * E) / S) * S ≤ redeem * E := Nat.div_mul_le_self (redeem * E) S
    exact Nat.le_trans h1 h2
  have hredLeE : redeemedSol ≤ E := by
    have : redeemedSol * S ≤ E * S := by
      have : redeem * E ≤ S * E := Nat.mul_le_mul_right E (by omega)
      rw [Nat.mul_comm S E] at this
      exact Nat.le_trans hmul this
    exact Nat.le_of_mul_le_mul_right this hSpos
  have hburnPos : 0 < E * burn := Nat.mul_pos hE hburn
  have hEq1 : (E - redeemedSol) * S + redeemedSol * S = E * S := by
    rw [← Nat.add_mul, Nat.sub_add_cancel hredLeE]
  have hEq2 : E * (S - burn - redeem) + E * burn + E * redeem = E * S := by
    have hsub : S - burn - redeem + burn + redeem = S := by omega
    calc
      E * (S - burn - redeem) + E * burn + E * redeem
          = E * (S - burn - redeem + burn + redeem) := by rw [Nat.mul_add, Nat.mul_add]
      _ = E * S := by rw [hsub]
  rw [Nat.mul_comm redeem E] at hmul
  omega

end ToroFormal.Waterfall6040
