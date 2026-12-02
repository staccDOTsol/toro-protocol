/-
  ToroFormal.RecursiveWrapVault
  Machine-checked formal verification of PR #694 single-layer and recursive
  2-layer WrapVault ("Shield Stacking": depth=1 `toroUSDC`, depth=2 `toro2USDC`)
  redemption solvency, zero-dilution, monotonic backing floor, fee-harvest lift,
  and Dutch auction monotonic decay invariants.

  Matches bit-for-bit:
  - `programs/toro-protocol/src/wrap.rs`:
      `quote_wrap_exact` (lines 421-435),
      `quote_unwrap_exact` (lines 444-469),
      `assert_floor_monotonic` (lines 482-499),
      `current_auction_price_torosol` (lines 504-530),
      `wrap_internal` (lines 1150-1323),
      `unwrap_internal` (lines 1424-1563),
      `handle_crank_harvest_and_burn` (lines 3022-3210).

  Zero `sorry`, zero custom axioms, pure Lean 4 kernel proofs.
-/

namespace ToroFormal.RecursiveWrapVault

abbrev BPS_DENOM : Nat := 10000
abbrev MAX_WRAP_UNWRAP_FEE_BPS : Nat := 1000
abbrev MAX_WRAP_MINT_FEE_BPS : Nat := 1000
abbrev MAX_COMBINED_WRAP_FEE_BPS : Nat := 5000
abbrev MAX_PROTOCOL_FEE_BPS : Nat := 5000
abbrev MAX_WRAP_REFERRAL_BPS : Nat := 100

/-- Exact ceiling fee calculation matching `slot_reference_fee.rs::calculate_fee_at`. -/
def calcFeeCeil (amount bps : Nat) : Nat :=
  if amount = 0 ∨ bps = 0 then 0
  else (amount * bps + (BPS_DENOM - 1)) / BPS_DENOM

/-- Exact floor BPS multiplication matching `math.rs::bps_mul_floor`. -/
def bpsFloor (amount bps : Nat) : Nat :=
  (amount * bps) / BPS_DENOM

/-- Exact PR #694 floor-monotonicity predicate (`wrap.rs:482-499`):
    `escrow_after / supply_after >= escrow_before / supply_before`
    encoded via exact integer cross-multiplication `escrow_after * supply_before >= escrow_before * supply_after`. -/
def floorMonotonic (escrowBefore supplyBefore escrowAfter supplyAfter : Nat) : Prop :=
  supplyBefore = 0 ∨ supplyAfter = 0 ∨ escrowAfter * supplyBefore ≥ escrowBefore * supplyAfter

/-- Single WrapVault state `(escrow, supply)` where `escrow` holds underlying tokens
    and `supply` is total circulating wrapped supply. -/
structure VaultState where
  escrow : Nat
  supply : Nat
  deriving Repr, DecidableEq

/-- Exact PR #694 `wrap` transition (modeling `wrap_internal` lines 1150-1322). -/
def wrapTransition
    (v : VaultState)
    (actualIn baseWrapBps slotRefBps protoFeeBps refBps minInitialWrap : Nat) :
    Option (VaultState × Nat × Nat) :=
  if actualIn = 0 ∨ baseWrapBps > MAX_WRAP_MINT_FEE_BPS
      ∨ protoFeeBps > MAX_PROTOCOL_FEE_BPS ∨ refBps > MAX_WRAP_REFERRAL_BPS then
    none
  else
    let effWrapBps := min (baseWrapBps + slotRefBps) MAX_COMBINED_WRAP_FEE_BPS
    let baseFee := calcFeeCeil actualIn baseWrapBps
    let totalFee := calcFeeCeil actualIn effWrapBps
    let slotRefFee := totalFee - baseFee
    if totalFee ≥ actualIn then
      none
    else
      let netIn := actualIn - totalFee
      let protoRep := bpsFloor slotRefFee protoFeeBps
      if v.supply = 0 then
        if netIn < minInitialWrap then none
        else
          let totalOut := netIn
          let refOut := bpsFloor totalOut refBps
          if refOut ≥ totalOut then none
          else
            let userOut := totalOut - refOut
            some (⟨v.escrow + actualIn - protoRep, totalOut⟩, userOut, refOut)
      else
        if v.escrow = 0 then none
        else
          let totalOut := (netIn * v.supply) / v.escrow
          if totalOut = 0 then none
          else
            let refOut := bpsFloor totalOut refBps
            if refOut ≥ totalOut then none
            else
              let userOut := totalOut - refOut
              some (⟨v.escrow + actualIn - protoRep, v.supply + totalOut⟩, userOut, refOut)

/-- Exact effective unwrap fee bps (`0` on 100% exit, else `min(unwrapFeeBps + slotRefBps, 5000)`). -/
def effUnwrapFeeBps (amount supply unwrapFeeBps slotRefBps : Nat) : Nat :=
  if amount = supply then 0
  else min (unwrapFeeBps + slotRefBps) MAX_COMBINED_WRAP_FEE_BPS

/-- Exact PR #694 `unwrap` transition (modeling `unwrap_internal` lines 1424-1562). -/
def unwrapTransition
    (v : VaultState)
    (amount unwrapFeeBps slotRefBps : Nat) :
    Option (VaultState × Nat × Nat) :=
  if amount = 0 ∨ v.supply = 0 ∨ amount > v.supply ∨ v.escrow = 0
      ∨ unwrapFeeBps > MAX_WRAP_UNWRAP_FEE_BPS then
    none
  else
    let gross := (amount * v.escrow) / v.supply
    if gross = 0 then none
    else
      let retained := calcFeeCeil gross (effUnwrapFeeBps amount v.supply unwrapFeeBps slotRefBps)
      if retained ≥ gross then none
      else
        let netOut := gross - retained
        some (⟨v.escrow - netOut, v.supply - amount⟩, netOut, retained)

/-! ### Helper Arithmetic Lemmas -/

private theorem calcFeeCeil_monotone_bps (amount b1 b2 : Nat) (h : b1 ≤ b2) :
    calcFeeCeil amount b1 ≤ calcFeeCeil amount b2 := by
  unfold calcFeeCeil
  by_cases ha : amount = 0
  · subst ha; simp
  by_cases hb1 : b1 = 0
  · subst hb1; simp
  have hb2 : b2 ≠ 0 := by omega
  have hc1 : ¬ (amount = 0 ∨ b1 = 0) := by omega
  have hc2 : ¬ (amount = 0 ∨ b2 = 0) := by omega
  simp only [hc1, hc2, ↓reduceIte]
  exact Nat.div_le_div_right (by have := Nat.mul_le_mul_left amount h; omega)

private theorem bpsFloor_le_self (x bps : Nat) (h : bps ≤ BPS_DENOM) :
    bpsFloor x bps ≤ x := by
  unfold bpsFloor BPS_DENOM at *
  have h1 : (x * bps) / 10000 ≤ (x * 10000) / 10000 :=
    Nat.div_le_div_right (Nat.mul_le_mul_left x h)
  rw [Nat.mul_div_cancel x (by decide : 0 < 10000)] at h1
  exact h1

/-! ### Single-Layer PR #694 Monotonicity & Solvency Theorems -/

/-- **THEOREM 1 (`wrap_internal` Exact Monotonic Backing Floor & Zero-Dilution Invariant)**:
    For ANY valid `wrapTransition` (with arbitrary realtime `wrap_fee_bps <= 1000`,
    PR #1508 `slotRefBps`, `protoFeeBps <= 5000`, and `refBps <= 100`), the post-wrap state
    STRICTLY preserves or increases backing per wrapped token:
    `escrowAfter * supplyBefore >= escrowBefore * supplyAfter`. -/
theorem wrapTransition_floor_monotonic
    (v v' : VaultState)
    (actualIn baseWrapBps slotRefBps protoFeeBps refBps minInitialWrap userOut refOut : Nat)
    (h : wrapTransition v actualIn baseWrapBps slotRefBps protoFeeBps refBps minInitialWrap =
         some (v', userOut, refOut)) :
    floorMonotonic v.escrow v.supply v'.escrow v'.supply ∧
    userOut + refOut + v.supply = v'.supply := by
  unfold wrapTransition at h
  dsimp only at h
  split at h
  · cases h
  rename_i hguard
  have hbaseLe : baseWrapBps ≤ MAX_WRAP_MINT_FEE_BPS := by omega
  have hprotoLe : protoFeeBps ≤ MAX_PROTOCOL_FEE_BPS := by omega
  split at h
  · cases h
  rename_i htotLt
  have hbaseLeEff : baseWrapBps ≤ min (baseWrapBps + slotRefBps) MAX_COMBINED_WRAP_FEE_BPS := by
    unfold MAX_WRAP_MINT_FEE_BPS at hbaseLe
    unfold MAX_COMBINED_WRAP_FEE_BPS
    omega
  have hfeeLe : calcFeeCeil actualIn baseWrapBps ≤
      calcFeeCeil actualIn (min (baseWrapBps + slotRefBps) MAX_COMBINED_WRAP_FEE_BPS) :=
    calcFeeCeil_monotone_bps actualIn _ _ hbaseLeEff
  have hprotoLeSlot : bpsFloor (calcFeeCeil actualIn (min (baseWrapBps + slotRefBps) MAX_COMBINED_WRAP_FEE_BPS) -
      calcFeeCeil actualIn baseWrapBps) protoFeeBps ≤
      calcFeeCeil actualIn (min (baseWrapBps + slotRefBps) MAX_COMBINED_WRAP_FEE_BPS) -
      calcFeeCeil actualIn baseWrapBps :=
    bpsFloor_le_self _ _ (Nat.le_trans hprotoLe (by decide))
  have hnetLeEscDelta : actualIn - calcFeeCeil actualIn (min (baseWrapBps + slotRefBps) MAX_COMBINED_WRAP_FEE_BPS) ≤
      actualIn - bpsFloor (calcFeeCeil actualIn (min (baseWrapBps + slotRefBps) MAX_COMBINED_WRAP_FEE_BPS) -
        calcFeeCeil actualIn baseWrapBps) protoFeeBps := by
    omega
  split at h
  · rename_i hsup0
    split at h
    · cases h
    split at h
    · cases h
    rename_i hminOk hrefLt
    cases h
    refine ⟨Or.inl hsup0, ?_⟩
    dsimp only
    omega
  · rename_i hsupNe
    split at h
    · cases h
    rename_i hescNe
    split at h
    · cases h
    split at h
    · cases h
    rename_i houtNe hrefLt
    cases h
    dsimp only
    let netIn := actualIn - calcFeeCeil actualIn (min (baseWrapBps + slotRefBps) MAX_COMBINED_WRAP_FEE_BPS)
    let protoRep := bpsFloor (calcFeeCeil actualIn (min (baseWrapBps + slotRefBps) MAX_COMBINED_WRAP_FEE_BPS) -
        calcFeeCeil actualIn baseWrapBps) protoFeeBps
    let totalOut := (netIn * v.supply) / v.escrow
    have hdiv : totalOut * v.escrow ≤ netIn * v.supply := Nat.div_mul_le_self (netIn * v.supply) v.escrow
    have hEscAfter : v.escrow + netIn ≤ v.escrow + actualIn - protoRep := by
      dsimp only [netIn, protoRep]
      omega
    have hcross : (v.escrow + actualIn - protoRep) * v.supply ≥ v.escrow * (v.supply + totalOut) := by
      have h1 : (v.escrow + netIn) * v.supply ≤ (v.escrow + actualIn - protoRep) * v.supply :=
        Nat.mul_le_mul_right v.supply hEscAfter
      have h2 : v.escrow * (v.supply + totalOut) = v.escrow * v.supply + v.escrow * totalOut :=
        Nat.mul_add _ _ _
      have h3 : (v.escrow + netIn) * v.supply = v.escrow * v.supply + netIn * v.supply :=
        Nat.add_mul _ _ _
      rw [Nat.mul_comm v.escrow totalOut] at h2
      omega
    refine ⟨Or.inr (Or.inr hcross), ?_⟩
    omega

/-- **THEOREM 2 (`unwrap_internal` Solvency, Exact Monotonic Floor & Zero-Dust Full Exit)**:
    For ANY valid `unwrapTransition`:
    1. Solvency: `netOut <= gross <= v.escrow` (escrow NEVER underflows).
    2. Monotonic floor: `escrowAfter * supplyBefore >= escrowBefore * supplyAfter` for ALL partial unwraps.
    3. Clean 100% exit: when `amount = v.supply`, `netOut = v.escrow`, `retained = 0`,
       `v'.escrow = 0`, `v'.supply = 0` (ZERO stranded dust!). -/
theorem unwrapTransition_solvent_and_monotonic
    (v v' : VaultState) (amount unwrapFeeBps slotRefBps netOut retained : Nat)
    (h : unwrapTransition v amount unwrapFeeBps slotRefBps = some (v', netOut, retained)) :
    netOut ≤ v.escrow ∧
    floorMonotonic v.escrow v.supply v'.escrow v'.supply ∧
    (amount = v.supply → netOut = v.escrow ∧ retained = 0 ∧ v'.escrow = 0 ∧ v'.supply = 0) := by
  unfold unwrapTransition at h
  dsimp only at h
  by_cases hg : amount = 0 ∨ v.supply = 0 ∨ amount > v.supply ∨ v.escrow = 0 ∨
      unwrapFeeBps > MAX_WRAP_UNWRAP_FEE_BPS
  · simp only [hg, ↓reduceIte] at h; cases h
  simp only [hg, ↓reduceIte] at h
  have hsupPos : 0 < v.supply := by omega
  have hamtLe : amount ≤ v.supply := by omega
  let gross := (amount * v.escrow) / v.supply
  by_cases hgr0 : gross = 0
  · change (if gross = 0 then none else _) = _ at h
    simp only [hgr0, ↓reduceIte] at h; cases h
  change (if gross = 0 then none else _) = _ at h
  simp only [hgr0, ↓reduceIte] at h
  let ret := calcFeeCeil gross (effUnwrapFeeBps amount v.supply unwrapFeeBps slotRefBps)
  by_cases hretGe : ret ≥ gross
  · change (if ret ≥ gross then none else _) = _ at h
    simp only [hretGe, ↓reduceIte] at h; cases h
  change (if ret ≥ gross then none else _) = _ at h
  simp only [hretGe, ↓reduceIte] at h
  cases h
  dsimp only
  have hgrossMul : gross * v.supply ≤ amount * v.escrow := Nat.div_mul_le_self _ _
  have hgrossLeEsc : gross ≤ v.escrow := by
    have h1 : amount * v.escrow ≤ v.supply * v.escrow := Nat.mul_le_mul_right v.escrow hamtLe
    rw [Nat.mul_comm v.supply v.escrow] at h1
    exact Nat.le_of_mul_le_mul_right (Nat.le_trans hgrossMul h1) hsupPos
  have hnetLeGross : gross - ret ≤ gross := Nat.sub_le _ _
  have hnetLeEsc : gross - ret ≤ v.escrow := Nat.le_trans hnetLeGross hgrossLeEsc
  have hmono : floorMonotonic v.escrow v.supply (v.escrow - (gross - ret)) (v.supply - amount) := by
    right; right
    have hnetMul : (gross - ret) * v.supply ≤ v.escrow * amount := by
      have h1 := Nat.le_trans (Nat.mul_le_mul_right v.supply hnetLeGross) hgrossMul
      rwa [Nat.mul_comm amount v.escrow] at h1
    have hEq1 : (v.escrow - (gross - ret)) * v.supply + (gross - ret) * v.supply = v.escrow * v.supply := by
      rw [← Nat.add_mul, Nat.sub_add_cancel hnetLeEsc]
    have hEq2 : v.escrow * (v.supply - amount) + v.escrow * amount = v.escrow * v.supply := by
      rw [← Nat.mul_add, Nat.sub_add_cancel hamtLe]
    omega
  refine ⟨hnetLeEsc, hmono, ?_⟩
  intro hfull
  have hgrossFull : gross = v.escrow := by
    dsimp only [gross]
    rw [hfull, Nat.mul_div_right v.escrow hsupPos]
  have hretZero : ret = 0 := by
    dsimp only [ret, effUnwrapFeeBps]
    simp [hfull, calcFeeCeil]
  change gross - ret = v.escrow ∧ ret = 0 ∧ v.escrow - (gross - ret) = 0 ∧ v.supply - amount = 0
  rw [hgrossFull, hretZero, hfull]
  exact ⟨by omega, rfl, by omega, by omega⟩

/-- **THEOREM 3 (`handle_crank_harvest_and_burn` Pre-Burn Protocol Rate Monotonicity)**:
    When `handle_crank_harvest_and_burn` (`wrap.rs:3046-3209`) burns `wfBurn + wfProto`
    wrapped tokens while unwrapping `protoUnwrapped = floor(wfProto * E / S)` at the
    PRE-BURN `(E, S)` rate:
    - Backing floor NEVER drops: `(E - protoUnwrapped) * S >= E * (S - wfBurn - wfProto)`.
    - Whenever `wfBurn > 0` and `E > 0`, backing floor STRICTLY RISES. -/
theorem harvest_and_burn_lifts_floor
    (E S wfBurn wfProto : Nat)
    (hS : wfBurn + wfProto < S) :
    let protoUnwrapped := (wfProto * E) / S
    (E - protoUnwrapped) * S ≥ E * (S - wfBurn - wfProto) ∧
    (0 < E → 0 < wfBurn → (E - protoUnwrapped) * S > E * (S - wfBurn - wfProto)) := by
  dsimp only
  have hSpos : 0 < S := by omega
  have hmul : ((wfProto * E) / S) * S ≤ E * wfProto := by
    rw [Nat.mul_comm E wfProto]
    exact Nat.div_mul_le_self (wfProto * E) S
  have hpLeE : (wfProto * E) / S ≤ E := by
    have h1 : E * wfProto ≤ E * S := Nat.mul_le_mul_left E (by omega)
    exact Nat.le_of_mul_le_mul_right (Nat.le_trans hmul h1) hSpos
  have hEq1 : (E - (wfProto * E) / S) * S + ((wfProto * E) / S) * S = E * S := by
    rw [← Nat.add_mul, Nat.sub_add_cancel hpLeE]
  have hEq2 : E * (S - wfBurn - wfProto) + E * wfBurn + E * wfProto = E * S := by
    have hsub : S - wfBurn - wfProto + wfBurn + wfProto = S := by omega
    calc
      E * (S - wfBurn - wfProto) + E * wfBurn + E * wfProto
          = E * (S - wfBurn - wfProto + wfBurn + wfProto) := by rw [Nat.mul_add, Nat.mul_add]
      _ = E * S := by rw [hsub]
  constructor
  · omega
  · intro hE hburn
    have hpos : 0 < E * wfBurn := Nat.mul_pos hE hburn
    omega

/-! ### Recursive 2-Layer WrapVault (Depth=1 `toroUSDC` -> Depth=2 `toro2USDC`) Invariants -/

/-- Coupled 2-layer recursive WrapVault state:
    - Depth 1 (`v1`, e.g. `toroUSDC`): holds `v1.escrow` base `USDC`, total supply `v1.supply`.
    - Depth 2 (`v2`, e.g. `toro2USDC`): holds `v2.escrow` of `toroUSDC`, total supply `v2.supply`.
    - SVM Token Supply Coupling Invariant: `v2.escrow <= v1.supply`. -/
structure RecursiveWrapState where
  v1 : VaultState
  v2 : VaultState
  deriving Repr, DecidableEq

/-- Solvency invariant for a 2-layer recursive WrapVault stack. -/
def recursiveSolvent (r : RecursiveWrapState) : Prop :=
  r.v2.escrow ≤ r.v1.supply

/-- Total base-asset (`USDC`) claimable by redeeming `amt2` units of depth-2 `toro2USDC`
    via `unwrap(depth=2) -> unwrap(depth=1)` (accounting for optional underlying T22 transfer fee
    `t22Fee1` withheld on `v1`'s mint during depth-2 escrow transfer). -/
def twoHopUnwrapBaseOut (r : RecursiveWrapState) (amt2 t22Fee1 : Nat) : Nat :=
  if r.v2.supply = 0 ∨ r.v1.supply = 0 then 0
  else
    (((amt2 * r.v2.escrow) / r.v2.supply - t22Fee1) * r.v1.escrow) / r.v1.supply

/-- **THEOREM 4 (Recursive Depth=1 / Depth=2 Redemption Solvency - 100% Full-Stack Bank-Run Proof)**:
    Under the SVM supply coupling invariant `v2.escrow <= v1.supply`:
    1. For ANY `amt2 <= v2.supply` (including `amt2 = v2.supply`, 100% simultaneous exit!),
       the total base `USDC` claimable by `toro2USDC` holders NEVER exceeds `v1.escrow`.
    2. Even after ALL `toro2USDC` holders redeem 100% to base `USDC`, the remaining
       non-escrowed `toroUSDC` holders (`v1.supply - v2.escrow` tokens) still have
       at least their original pro-rata `USDC` backing. -/
theorem recursive_wrap_full_solvency
    (r : RecursiveWrapState) (amt2 t22Fee1 : Nat)
    (hsolv : recursiveSolvent r)
    (hamt2 : amt2 ≤ r.v2.supply) :
    twoHopUnwrapBaseOut r amt2 t22Fee1 ≤ r.v1.escrow ∧
    (0 < r.v1.supply →
      (r.v1.escrow - twoHopUnwrapBaseOut r amt2 t22Fee1) * r.v1.supply ≥
      r.v1.escrow * (r.v1.supply - r.v2.escrow)) := by
  unfold twoHopUnwrapBaseOut recursiveSolvent at *
  by_cases hz : r.v2.supply = 0 ∨ r.v1.supply = 0
  · simp only [hz, ↓reduceIte]
    refine ⟨Nat.zero_le _, fun _ => ?_⟩
    simp only [Nat.sub_zero]
    exact Nat.mul_le_mul_left r.v1.escrow (Nat.sub_le _ _)
  · simp only [hz, ↓reduceIte]
    have h2pos : 0 < r.v2.supply := by omega
    have h1pos : 0 < r.v1.supply := by omega
    have hgrossLeE2 : (amt2 * r.v2.escrow) / r.v2.supply ≤ r.v2.escrow := by
      have h1 : (amt2 * r.v2.escrow) / r.v2.supply * r.v2.supply ≤ amt2 * r.v2.escrow :=
        Nat.div_mul_le_self _ _
      have h2 : amt2 * r.v2.escrow ≤ r.v2.supply * r.v2.escrow :=
        Nat.mul_le_mul_right r.v2.escrow hamt2
      rw [Nat.mul_comm r.v2.supply r.v2.escrow] at h2
      exact Nat.le_of_mul_le_mul_right (Nat.le_trans h1 h2) h2pos
    let net1 := (amt2 * r.v2.escrow) / r.v2.supply - t22Fee1
    have hnet1LeE2 : net1 ≤ r.v2.escrow := Nat.le_trans (Nat.sub_le _ _) hgrossLeE2
    have hnet1LeS1 : net1 ≤ r.v1.supply := Nat.le_trans hnet1LeE2 hsolv
    let outBase := (net1 * r.v1.escrow) / r.v1.supply
    have houtMul : outBase * r.v1.supply ≤ net1 * r.v1.escrow := Nat.div_mul_le_self _ _
    have houtLeE1 : outBase ≤ r.v1.escrow := by
      have h1 : net1 * r.v1.escrow ≤ r.v1.supply * r.v1.escrow :=
        Nat.mul_le_mul_right r.v1.escrow hnet1LeS1
      rw [Nat.mul_comm r.v1.supply r.v1.escrow] at h1
      exact Nat.le_of_mul_le_mul_right (Nat.le_trans houtMul h1) h1pos
    change outBase ≤ r.v1.escrow ∧
      (0 < r.v1.supply → (r.v1.escrow - outBase) * r.v1.supply ≥ r.v1.escrow * (r.v1.supply - r.v2.escrow))
    refine ⟨houtLeE1, fun _ => ?_⟩
    have houtMulE2 : outBase * r.v1.supply ≤ r.v1.escrow * r.v2.escrow := by
      have h1 := Nat.le_trans houtMul (Nat.mul_le_mul_right r.v1.escrow hnet1LeE2)
      rwa [Nat.mul_comm r.v2.escrow r.v1.escrow] at h1
    have hEq1 : (r.v1.escrow - outBase) * r.v1.supply + outBase * r.v1.supply = r.v1.escrow * r.v1.supply := by
      rw [← Nat.add_mul, Nat.sub_add_cancel houtLeE1]
    have hEq2 : r.v1.escrow * (r.v1.supply - r.v2.escrow) + r.v1.escrow * r.v2.escrow =
        r.v1.escrow * r.v1.supply := by
      rw [← Nat.mul_add, Nat.sub_add_cancel hsolv]
    omega

/-- **THEOREM 5 (Recursive 2-Layer Composite NAV Zero-Dilution Theorem)**:
    Whenever layer 1 (`toroUSDC`) satisfies `E1' * S1 >= E1 * S1'` AND layer 2 (`toro2USDC`)
    satisfies `E2' * S2 >= E2 * S2'`, the composite base-USDC backing per `toro2USDC` is
    STRICTLY NON-DECREASING (ZERO DILUTION):
    `(E2' * E1') * (S2 * S1) >= (E2 * E1) * (S2' * S1')`. -/
theorem recursive_composite_nav_zero_dilution
    (E1 S1 E1' S1' E2 S2 E2' S2' : Nat)
    (h1 : E1' * S1 ≥ E1 * S1')
    (h2 : E2' * S2 ≥ E2 * S2') :
    (E2' * E1') * (S2 * S1) ≥ (E2 * E1) * (S2' * S1') := by
  have hmul : (E2' * S2) * (E1' * S1) ≥ (E2 * S2') * (E1 * S1') :=
    Nat.mul_le_mul h2 h1
  have hL : (E2' * E1') * (S2 * S1) = (E2' * S2) * (E1' * S1) := by
    calc
      (E2' * E1') * (S2 * S1) = E2' * (E1' * (S2 * S1)) := Nat.mul_assoc _ _ _
      _ = E2' * ((S2 * E1') * S1) := by rw [← Nat.mul_assoc E1' S2 S1, Nat.mul_comm E1' S2]
      _ = E2' * (S2 * (E1' * S1)) := by rw [Nat.mul_assoc S2 E1' S1]
      _ = (E2' * S2) * (E1' * S1) := (Nat.mul_assoc _ _ _).symm
  have hR : (E2 * E1) * (S2' * S1') = (E2 * S2') * (E1 * S1') := by
    calc
      (E2 * E1) * (S2' * S1') = E2 * (E1 * (S2' * S1')) := Nat.mul_assoc _ _ _
      _ = E2 * ((S2' * E1) * S1') := by rw [← Nat.mul_assoc E1 S2' S1', Nat.mul_comm E1 S2']
      _ = E2 * (S2' * (E1 * S1')) := by rw [Nat.mul_assoc S2' E1 S1']
      _ = (E2 * S2') * (E1 * S1') := (Nat.mul_assoc _ _ _).symm
  rw [hL, hR]
  exact hmul

/-- **THEOREM 6 (Strict Composite Appreciation From Either Layer)**:
    If layer 1 strictly appreciates (`E1' * S1 > E1 * S1'`) while layer 2 is non-dilutive
    (`E2' * S2 >= E2 * S2' > 0`), then composite `toro2USDC` NAV STRICTLY RISES! -/
theorem recursive_composite_nav_strict_lift_from_layer1
    (E1 S1 E1' S1' E2 S2 E2' S2' : Nat)
    (h1 : E1' * S1 > E1 * S1')
    (h2 : E2' * S2 ≥ E2 * S2')
    (h2pos : 0 < E2 * S2') :
    (E2' * E1') * (S2 * S1) > (E2 * E1) * (S2' * S1') := by
  have hmul1 : (E2 * S2') * (E1 * S1') < (E2 * S2') * (E1' * S1) :=
    Nat.mul_lt_mul_of_pos_left h1 h2pos
  have hmul2 : (E2 * S2') * (E1' * S1) ≤ (E2' * S2) * (E1' * S1) :=
    Nat.mul_le_mul_right (E1' * S1) h2
  have hstrict : (E2 * S2') * (E1 * S1') < (E2' * S2) * (E1' * S1) :=
    Nat.lt_of_lt_of_le hmul1 hmul2
  have hL : (E2' * E1') * (S2 * S1) = (E2' * S2) * (E1' * S1) := by
    calc
      (E2' * E1') * (S2 * S1) = E2' * (E1' * (S2 * S1)) := Nat.mul_assoc _ _ _
      _ = E2' * ((S2 * E1') * S1) := by rw [← Nat.mul_assoc E1' S2 S1, Nat.mul_comm E1' S2]
      _ = E2' * (S2 * (E1' * S1)) := by rw [Nat.mul_assoc S2 E1' S1]
      _ = (E2' * S2) * (E1' * S1) := (Nat.mul_assoc _ _ _).symm
  have hR : (E2 * E1) * (S2' * S1') = (E2 * S2') * (E1 * S1') := by
    calc
      (E2 * E1) * (S2' * S1') = E2 * (E1 * (S2' * S1')) := Nat.mul_assoc _ _ _
      _ = E2 * ((S2' * E1) * S1') := by rw [← Nat.mul_assoc E1 S2' S1', Nat.mul_comm E1 S2']
      _ = E2 * (S2' * (E1 * S1')) := by rw [Nat.mul_assoc S2' E1 S1']
      _ = (E2 * S2') * (E1 * S1') := (Nat.mul_assoc _ _ _).symm
  rw [hL, hR]
  exact hstrict

/-! ### Dutch Auction Monotonic Decay & Floor Safety (`wrap.rs:504-530`) -/

def dutchAuctionPrice (startPrice minBid duration elapsed : Nat) : Nat :=
  if duration = 0 then minBid
  else if startPrice ≤ minBid then minBid
  else if elapsed ≥ duration then minBid
  else
    minBid + ((startPrice - minBid) * (duration - elapsed) + (duration - 1)) / duration

/-- **THEOREM 7 (Dutch Auction Bounded & Monotonically Non-Increasing in Time)**:
    For `duration > 0` and `elapsed1 <= elapsed2`:
    1. `minBid <= dutchAuctionPrice <= max startPrice minBid`
    2. `dutchAuctionPrice ... elapsed2 <= dutchAuctionPrice ... elapsed1`. -/
theorem dutchAuctionPrice_bounded_and_monotone
    (startPrice minBid duration e1 e2 : Nat)
    (hdur : 0 < duration) (he : e1 ≤ e2) :
    minBid ≤ dutchAuctionPrice startPrice minBid duration e1 ∧
    dutchAuctionPrice startPrice minBid duration e1 ≤ max startPrice minBid ∧
    dutchAuctionPrice startPrice minBid duration e2 ≤ dutchAuctionPrice startPrice minBid duration e1 := by
  unfold dutchAuctionPrice
  have hnd : duration ≠ 0 := by omega
  simp only [hnd, ↓reduceIte]
  by_cases hle : startPrice ≤ minBid
  · simp only [hle, ↓reduceIte]
    omega
  · simp only [hle, ↓reduceIte]
    have hmax : max startPrice minBid = startPrice := by omega
    rw [hmax]
    have hbound : ∀ e : Nat, ¬ (e ≥ duration) →
        minBid + ((startPrice - minBid) * (duration - e) + (duration - 1)) / duration ≤ startPrice := by
      intro e _
      have hrem : duration - e ≤ duration := Nat.sub_le _ _
      have hmul : (startPrice - minBid) * (duration - e) + (duration - 1) ≤
          (startPrice - minBid) * duration + (duration - 1) := by
        have := Nat.mul_le_mul_left (startPrice - minBid) hrem
        omega
      have hdiv : ((startPrice - minBid) * (duration - e) + (duration - 1)) / duration ≤
          ((startPrice - minBid) * duration + (duration - 1)) / duration :=
        Nat.div_le_div_right hmul
      have hcancel : ((startPrice - minBid) * duration + (duration - 1)) / duration = startPrice - minBid := by
        rw [Nat.mul_comm, Nat.mul_add_div hdur]
        have : (duration - 1) / duration = 0 := Nat.div_eq_of_lt (by omega)
        omega
      omega
    by_cases he1 : e1 ≥ duration
    · have he2 : e2 ≥ duration := by omega
      simp only [he1, he2, ↓reduceIte]
      omega
    · simp only [he1, ↓reduceIte]
      have h1 := hbound e1 he1
      by_cases he2 : e2 ≥ duration
      · simp only [he2, ↓reduceIte]
        exact ⟨Nat.le_add_right _ _, h1, Nat.le_add_right _ _⟩
      · simp only [he2, ↓reduceIte]
        have hremLe : duration - e2 ≤ duration - e1 := Nat.sub_le_sub_left he duration
        have hdivLe : ((startPrice - minBid) * (duration - e2) + (duration - 1)) / duration ≤
            ((startPrice - minBid) * (duration - e1) + (duration - 1)) / duration :=
          Nat.div_le_div_right (by have := Nat.mul_le_mul_left (startPrice - minBid) hremLe; omega)
        exact ⟨Nat.le_add_right _ _, h1, Nat.add_le_add_left hdivLe minBid⟩

end ToroFormal.RecursiveWrapVault
