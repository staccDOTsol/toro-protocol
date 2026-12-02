/-
  ToroFormal.V23Hardening
  Machine-checked Lean 4 sign-off of the toro_protocol v2.3 Rust hardening wave (#1240):
  - Fix 1 (`liq_manager.rs:4939`, disc 23 `handle_recenter_to_floor`, `require_range_changed: true`)
  - Fix 2 (`liq_manager.rs:6699-6765`, disc 30 `classify_graph_edge_tier` + Width guard)
  - Fix 5 (`liq_manager.rs:2353-2409`, disc 29 exact U256 value-weighted rebalance)
  - Fix 6 (`liq_manager.rs:332-363`, `PairTwapRing` lag-integrated volatility)
  - Fix 7 (`wrap.rs` disc 13 mandatory `opt_managed_pair`, and disc 5 / disc 16 Zeno lockout
          `clock.epoch < fc.newer_epoch` in `launchpad.rs` and `wrap.rs`)

  Zero `sorry`, zero custom axioms, pure Lean 4 kernel proofs.
-/
import ToroFormal.RecenterMonotonicity
import ToroFormal.RedTeamAndSanctumBounds

namespace ToroFormal.V23Hardening

open ToroFormal.RecenterMonotonicity
open ToroFormal.RedTeamAndSanctumBounds (GuardedT22State effectiveT22Bps guardedSetTransferFee
  wrapCrankAddLiqBps)

/-! ### Section 1: Fix 1, disc 23 `recenter_to_floor` no-op churn closed -/

/-- v2.3 disc 23 gate: `prepare_range_move` with `require_range_changed: true`
    (`liq_manager.rs:4939`). -/
def disc23GateV23 (spotTick oldTl oldTu newTl newTu hysteresis : Int) : Bool :=
  prepareRangeMoveGate spotTick oldTl oldTu newTl newTu hysteresis true

/-- **THEOREM V23-1a**: every call accepted by the v2.3 disc 23 gate strictly moves the range,
    for ALL inputs. No identical-range `decrease -> close -> open -> increase` cycle can pass. -/
theorem v23_disc23_accept_implies_range_changed
    (spotTick oldTl oldTu newTl newTu hysteresis : Int)
    (h : disc23GateV23 spotTick oldTl oldTu newTl newTu hysteresis = true) :
    newTl ≠ oldTl ∨ newTu ≠ oldTu := by
  by_cases h1 : newTl = oldTl
  · by_cases h2 : newTu = oldTu
    · subst h1
      subst h2
      unfold disc23GateV23 at h
      rw [requireRangeChanged_rejects_noop] at h
      exact absurd h Bool.false_ne_true
    · exact Or.inr h2
  · exact Or.inl h1

/-- **THEOREM V23-1b**: the exact live `DnNSoB1K` griefing witness from
    `recenter_to_floor_noop_churn_counterexample` is now REJECTED on chain. -/
theorem v23_disc23_closes_DnNSoB1K_noop_churn :
    let (newTl, newTu) := computeFloorAnchoredRange 17828 18738 128 128 8 false true
    disc23GateV23 18738 17696 17960 newTl newTu 16 = false := by
  decide

/-! ### Section 2: Fix 5, disc 29 exact value-weighted rebalance (`R1`) -/

/-- Ceil division as computed on chain: `q + (rem != 0)` (`liq_manager.rs:2375-2395`). -/
def ceilQ (n d : Nat) : Nat :=
  n / d + (if n % d = 0 then 0 else 1)

/-- Exact mirror of the v2.3 in-range core of `compute_lst_balancing_convert_amount`
    (`liq_manager.rs:2353-2409`): `vt = floor(v_toro >> s)`, `va = ceil(v_asset >> s)`,
    `Tc = ceil(avail_torosol / P)`, and
    `x = min(floor((A * vt - Tc * va) / (vt + va)), A)`. -/
def v23RebalanceX (A Tc vt va : Nat) : Nat :=
  if vt = 0 then 0
  else if va = 0 then A
  else if A * vt ≤ Tc * va then 0
  else min ((A * vt - Tc * va) / (vt + va)) A

theorem ceilQ_mul_ge (n d : Nat) (hd : 0 < d) : n ≤ ceilQ n d * d := by
  unfold ceilQ
  have hdm := Nat.div_add_mod n d
  have hlt := Nat.mod_lt n hd
  have hcomm : d * (n / d) = n / d * d := Nat.mul_comm _ _
  by_cases hz : n % d = 0
  · rw [ite_eq_left hz, Nat.add_zero]
    omega
  · rw [ite_eq_right hz, Nat.add_mul, Nat.one_mul]
    omega

/-- **THEOREM V23-5a (Bounded)**: the converted amount never exceeds the available asset. -/
theorem v23_rebalance_le_avail (A Tc vt va : Nat) : v23RebalanceX A Tc vt va ≤ A := by
  unfold v23RebalanceX
  by_cases h1 : vt = 0
  · rw [ite_eq_left h1]; exact Nat.zero_le _
  · rw [ite_eq_right h1]
    by_cases h2 : va = 0
    · rw [ite_eq_left h2]; exact Nat.le_refl _
    · rw [ite_eq_right h2]
      by_cases h3 : A * vt ≤ Tc * va
      · rw [ite_eq_left h3]; exact Nat.zero_le _
      · rw [ite_eq_right h3]; exact Nat.min_le_right _ _

/-- **THEOREM V23-5b (Never Overshoots, cross-multiplied `x <= x*`)**:
    `x * (vt + va) <= A * vt - Tc * va`. -/
theorem v23_rebalance_le_exact (A Tc vt va : Nat) (hvt : 0 < vt) (hva : 0 < va) :
    v23RebalanceX A Tc vt va * (vt + va) ≤ A * vt - Tc * va := by
  unfold v23RebalanceX
  rw [ite_eq_right (Nat.pos_iff_ne_zero.mp hvt), ite_eq_right (Nat.pos_iff_ne_zero.mp hva)]
  by_cases h3 : A * vt ≤ Tc * va
  · rw [ite_eq_left h3, Nat.zero_mul]; exact Nat.zero_le _
  · rw [ite_eq_right h3]
    calc min ((A * vt - Tc * va) / (vt + va)) A * (vt + va)
        ≤ ((A * vt - Tc * va) / (vt + va)) * (vt + va) :=
          Nat.mul_le_mul_right _ (Nat.min_le_left _ _)
      _ ≤ A * vt - Tc * va := Nat.div_mul_le_self _ _

/-- **THEOREM V23-5c (Post-Swap Asset Side Never Drained Below Target)**:
    whenever the crank converts anything (`x > 0`), the post-swap value split still satisfies
    `(Tc + x) * va <= (A - x) * vt` (toroSOL side never exceeds its target weight). -/
theorem v23_rebalance_no_overshoot (A Tc vt va : Nat) (hvt : 0 < vt) (hva : 0 < va)
    (hx : 0 < v23RebalanceX A Tc vt va) :
    (Tc + v23RebalanceX A Tc vt va) * va ≤ (A - v23RebalanceX A Tc vt va) * vt := by
  have hle := v23_rebalance_le_exact A Tc vt va hvt hva
  have hA := v23_rebalance_le_avail A Tc vt va
  generalize v23RebalanceX A Tc vt va = x at hle hA hx
  rw [Nat.mul_add] at hle
  rw [Nat.add_mul, Nat.sub_mul]
  have hxvt : x * vt ≤ A * vt := Nat.mul_le_mul_right _ hA
  have hxpos : 0 < x * vt := Nat.mul_pos hx hvt
  omega

/-- **THEOREM V23-5d (Downshift Is Conservative)**: with `vt = floor(vtF / 2^s)` and
    `va = ceil(vaF / 2^s)`, the computed ratio never exceeds the exact ratio:
    `vt * vaF <= vtF * va`. -/
theorem v23_downshift_conservative (vtF vaF s : Nat) :
    (vtF / 2 ^ s) * vaF ≤ vtF * ceilQ vaF (2 ^ s) := by
  have hk : 0 < 2 ^ s := Nat.two_pow_pos s
  have h1 : (vtF / 2 ^ s) * 2 ^ s ≤ vtF := Nat.div_mul_le_self _ _
  have h2 : vaF ≤ ceilQ vaF (2 ^ s) * 2 ^ s := ceilQ_mul_ge vaF (2 ^ s) hk
  calc (vtF / 2 ^ s) * vaF
      ≤ (vtF / 2 ^ s) * (ceilQ vaF (2 ^ s) * 2 ^ s) := Nat.mul_le_mul_left _ h2
    _ = ((vtF / 2 ^ s) * 2 ^ s) * ceilQ vaF (2 ^ s) := by
        rw [Nat.mul_comm (ceilQ vaF (2 ^ s)) (2 ^ s), ← Nat.mul_assoc]
    _ ≤ vtF * ceilQ vaF (2 ^ s) := Nat.mul_le_mul_right _ h1

/-- **THEOREM V23-5e (No Overshoot Against The EXACT CLMM Weights)**: if the computed weights are
    conservative (`vt * vaT <= vtT * va`, Theorem V23-5d) then the no-overshoot inequality of
    Theorem V23-5c transfers to the exact full-precision weights `(vtT, vaT)`. -/
theorem v23_no_overshoot_transfers_to_exact_weights
    (L R vt va vtT vaT : Nat) (hva : 0 < va)
    (hcomp : L * va ≤ R * vt) (hratio : vt * vaT ≤ vtT * va) :
    L * vaT ≤ R * vtT := by
  have key : (L * vaT) * va ≤ (R * vtT) * va :=
    calc (L * vaT) * va = (L * va) * vaT := by
          rw [Nat.mul_assoc, Nat.mul_comm vaT va, ← Nat.mul_assoc]
      _ ≤ (R * vt) * vaT := Nat.mul_le_mul_right _ hcomp
      _ = R * (vt * vaT) := Nat.mul_assoc _ _ _
      _ ≤ R * (vtT * va) := Nat.mul_le_mul_left _ hratio
      _ = (R * vtT) * va := (Nat.mul_assoc _ _ _).symm
  exact Nat.le_of_mul_le_mul_right key hva

/-- **THEOREM V23-5f (Conservative `ceil(T / P)`)**: if the exact toroSOL value is `n / d` asset
    units and `Tc = ceilQ n d`, then `Tc * d >= n`, so pricing toroSOL at `Tc` can only shrink `x`. -/
theorem v23_toro_value_ceil_conservative (n d : Nat) (hd : 0 < d) : n ≤ ceilQ n d * d :=
  ceilQ_mul_ge n d hd

/-- **THEOREM V23-5g (Floor-Tight)**: the computed amount is within ONE atom of the exact optimum:
    `A * vt - Tc * va < (x + 1) * (vt + va)`, and the `min(_, A)` clamp never binds. -/
theorem v23_rebalance_floor_tight (A Tc vt va : Nat) (hvt : 0 < vt) (hva : 0 < va)
    (himb : Tc * va < A * vt) :
    A * vt - Tc * va < (v23RebalanceX A Tc vt va + 1) * (vt + va) := by
  have hden : 0 < vt + va := Nat.add_pos_left hvt va
  have hq : (A * vt - Tc * va) / (vt + va) ≤ A := by
    have hmul : (A * vt - Tc * va) / (vt + va) * (vt + va) ≤ A * (vt + va) :=
      calc (A * vt - Tc * va) / (vt + va) * (vt + va) ≤ A * vt - Tc * va := Nat.div_mul_le_self _ _
        _ ≤ A * vt := Nat.sub_le _ _
        _ ≤ A * (vt + va) := Nat.mul_le_mul_left _ (Nat.le_add_right _ _)
    exact Nat.le_of_mul_le_mul_right hmul hden
  have hx : v23RebalanceX A Tc vt va = (A * vt - Tc * va) / (vt + va) := by
    unfold v23RebalanceX
    rw [ite_eq_right (Nat.pos_iff_ne_zero.mp hvt), ite_eq_right (Nat.pos_iff_ne_zero.mp hva),
      ite_eq_right (Nat.not_le.mpr himb)]
    exact Nat.min_eq_left hq
  rw [hx]
  have hdm := Nat.div_add_mod (A * vt - Tc * va) (vt + va)
  have hlt := Nat.mod_lt (A * vt - Tc * va) hden
  have hcomm : (vt + va) * ((A * vt - Tc * va) / (vt + va)) =
      ((A * vt - Tc * va) / (vt + va)) * (vt + va) := Nat.mul_comm _ _
  rw [Nat.add_mul, Nat.one_mul]
  omega

/-- **THEOREM V23-5h (R1a 10x Overshoot Eliminated)**: on the `#1144` 95/5 witness with
    `avail_torosol = 0` (`vt : va = 1 : 19`, `A = 20k`), v2.3 converts exactly `k = A / 20`,
    whereas v2.2 converted `A / 2 = 10k` (`R1a_buggy_rebalance_10x_overshoot`). -/
theorem v23_R1a_overshoot_eliminated (k : Nat) (hk : 0 < k) :
    v23RebalanceX (20 * k) 0 1 19 = k ∧ (20 * k * 5000) / 10000 = 10 * k := by
  have h1 : ¬ ((1 : Nat) = 0) := by decide
  have h2 : ¬ ((19 : Nat) = 0) := by decide
  have h3 : ¬ (20 * k * 1 ≤ 0 * 19) := by omega
  unfold v23RebalanceX
  rw [ite_eq_right h1, ite_eq_right h2, ite_eq_right h3]
  constructor <;> omega

/-- **THEOREM V23-5i (u128 Overflow Freedom)**: with `avail_asset < 2^64` and both downshifted
    weights `< 2^63`, `avail_asset * v_toro < 2^127` and `v_toro + v_asset < 2^64`, so the
    `saturating_mul` on `lhs` and the `den` sum are exact in `u128`. -/
theorem v23_rebalance_u128_no_overflow (A vt va : Nat)
    (hA : A < 2 ^ 64) (hvt : vt < 2 ^ 63) (hva : va < 2 ^ 63) :
    A * vt < 2 ^ 127 ∧ vt + va < 2 ^ 64 := by
  constructor
  · have hle : A * vt ≤ (2 ^ 64 - 1) * (2 ^ 63 - 1) :=
      Nat.mul_le_mul (by omega) (by omega)
    have hlit : (2 ^ 64 - 1) * (2 ^ 63 - 1) < 2 ^ 127 := by decide
    omega
  · omega

/-! ### Section 3: Fix 6, `PairTwapRing` lag-integrated volatility (`R2`) -/

/-- v2.3 volatility accumulator step of `PairTwapRing::record` (`liq_manager.rs:332-363`):
    integrates the HELD volatility `last_eff_vol_bps * dt`, then stores
    `min(max(move_bps, divergence_bps), 10_000)` for the NEXT interval. -/
def v23VolStep (cumDelta lastVol dt moveBps divBps : Nat) : Nat × Nat :=
  (cumDelta + lastVol * dt, min (max moveBps divBps) 10000)

/-- **THEOREM V23-6a (Flash Spike Has Zero Immediate Weight)**: the cumulative volatility after a
    record is independent of the current (possibly flash-manipulated) move, and the stored value
    always fits `u16` (`<= 10_000 < 65_536`, so `as u16` never truncates). -/
theorem v23_twap_vol_flash_spike_zero_immediate_weight
    (cum lastVol dt m1 d1 m2 d2 : Nat) :
    (v23VolStep cum lastVol dt m1 d1).1 = (v23VolStep cum lastVol dt m2 d2).1 ∧
    (v23VolStep cum lastVol dt m1 d1).2 ≤ 10000 ∧
    (v23VolStep cum lastVol dt m1 d1).2 < 65536 := by
  unfold v23VolStep
  have := Nat.min_le_right (max m1 d1) 10000
  exact ⟨rfl, this, by omega⟩

/-- **THEOREM V23-6b (Spike Weight Deferred To The Next Spaced Interval)**: over interval 1 the
    realized-vol TWAP equals the PRIOR held vol `v0` for ANY spike `V`; the spike only enters the
    accumulator with weight `dt2` (the NEXT `>= 15s`-spaced interval), capped at `10_000`. -/
theorem v23_twap_vol_spike_deferred
    (cum v0 dt1 dt2 V m2 d2 : Nat) (hdt1 : 0 < dt1) :
    ((v23VolStep cum v0 dt1 V 0).1 - cum) / dt1 = v0 ∧
    (v23VolStep (v23VolStep cum v0 dt1 V 0).1 (v23VolStep cum v0 dt1 V 0).2 dt2 m2 d2).1 =
      cum + v0 * dt1 + min V 10000 * dt2 := by
  unfold v23VolStep
  simp only [Nat.max_zero]
  refine ⟨?_, trivial⟩
  rw [Nat.add_sub_cancel_left, Nat.mul_div_cancel v0 hdt1]

/-! ### Section 4: Fix 7b, disc 5 / disc 16 Zeno lockout liveness -/

/-- Applies an arbitrary (adversarial) sequence of `(epoch, requested_bps)` crank calls through the
    v2.3 guarded `SetTransferFee` path (`curEp < newerEp -> no-op`). -/
def applyCalls (st : GuardedT22State) : List (Nat × Nat) → GuardedT22State
  | [] => st
  | (e, b) :: rest => applyCalls (guardedSetTransferFee st e b) rest

/-- **THEOREM V23-7a (No Starvation Under ANY Call Sequence)**: while a fee change is pending,
    NO sequence of permissionless cranks (any length, any requested bps) can modify the mint's
    fee schedule, so the pending fee becomes effective exactly at `newerEp`. -/
theorem v23_zeno_lockout_no_starvation
    (st : GuardedT22State) (calls : List (Nat × Nat))
    (hpending : ∀ c ∈ calls, c.1 < st.newerEp) :
    applyCalls st calls = st ∧ effectiveT22Bps (applyCalls st calls) st.newerEp = st.newerBps := by
  have hfix : applyCalls st calls = st := by
    induction calls with
    | nil => rfl
    | cons c rest ih =>
      obtain ⟨e, b⟩ := c
      have he : e < st.newerEp := hpending (e, b) (List.mem_cons_self ..)
      have hstep : guardedSetTransferFee st e b = st := by
        unfold guardedSetTransferFee
        rw [ite_eq_left he]
      show applyCalls (guardedSetTransferFee st e b) rest = st
      rw [hstep]
      exact ih (fun c hc => hpending c (List.mem_cons_of_mem _ hc))
  refine ⟨hfix, ?_⟩
  rw [hfix]
  unfold effectiveT22Bps
  rw [ite_eq_left (Nat.le_refl _)]

/-- **THEOREM V23-7b (Scheduled Fee ALWAYS Activates At `e0 + 2`)**: once a crank at a ready
    epoch `e0 >= newerEp` schedules fee `f1`, every later crank at any epoch `< e0 + 2` is a no-op
    and `f1` is the effective transfer fee at epoch `e0 + 2`. -/
theorem v23_zeno_lockout_scheduled_fee_activates
    (st0 : GuardedT22State) (e0 f1 : Nat) (calls : List (Nat × Nat))
    (hready : e0 ≥ st0.newerEp) (hcalls : ∀ c ∈ calls, c.1 < e0 + 2) :
    effectiveT22Bps (applyCalls (guardedSetTransferFee st0 e0 f1) calls) (e0 + 2) = f1 := by
  have hst1 : guardedSetTransferFee st0 e0 f1 = ⟨st0.newerBps, f1, e0 + 2⟩ := by
    unfold guardedSetTransferFee
    rw [ite_eq_right (Nat.not_lt.mpr hready)]
  rw [hst1]
  exact (v23_zeno_lockout_no_starvation ⟨st0.newerBps, f1, e0 + 2⟩ calls hcalls).2

/-! ### Section 5: Fix 7a, disc 13 mandatory `opt_managed_pair` (`R3`) -/

/-- v2.3 disc 13 `handle_crank_harvest_and_burn` Auto-LP leg (`wrap.rs`): fails closed (`none`,
    `ToroError::Unauthorized`) when a ManagedPair is stored but `opt_managed_pair` or
    `opt_pair_ata` is omitted; otherwise returns the effective add-liquidity bps. -/
def v23WrapCrankAddLiq (storedBurnBps : Nat) (storedPairBound optManagedPair optPairAta : Bool) :
    Option Nat :=
  if storedPairBound && !(optManagedPair && optPairAta) then none
  else some (wrapCrankAddLiqBps storedBurnBps (optManagedPair && optPairAta))

/-- **THEOREM V23-7c (Auto-LP Bypass Closed)**: whenever a ManagedPair is bound, every SUCCESSFUL
    disc 13 crank routes between `10%` and `50%` of proceeds into Auto-LP (the v2.2 `0%` bypass of
    `R3_wrap_crank_autolp_bypass_and_fix` is unreachable). -/
theorem v23_R3_bound_pair_autolp_always_flows
    (b : Nat) (om oa : Bool) (r : Nat)
    (h : v23WrapCrankAddLiq b true om oa = some r) :
    1000 ≤ r ∧ r ≤ 5000 := by
  cases om <;> cases oa <;>
    simp [v23WrapCrankAddLiq, wrapCrankAddLiqBps] at h <;> omega

/-! ### Section 6: Fix 2, disc 30 `handle_graph` Width gate + live mainnet audit -/

/-- Abstract inputs of the v2.3 Width path (`classify_graph_edge_tier` + Width `require!`). -/
structure WidthEdge where
  cfgEmpire : Bool
  cfgOrcaMainnet : Bool
  isMember : Bool
  crossTwapOk : Bool
  isCanonicalQuote : Bool
  pythOk : Bool
  aOurs : Bool
  bOurs : Bool
  liquidity : Nat
  tickLower : Int
  tickUpper : Int
  tickCurrent : Int
  deriving Repr, DecidableEq

/-- Mirror of v2.3 `classify_graph_edge_tier` (`liq_manager.rs:6699-6765`). -/
def classifyTierV23 (e : WidthEdge) : Option Nat :=
  if !(e.cfgEmpire || e.cfgOrcaMainnet) then none
  else if e.isMember then (if e.crossTwapOk then some 0 else none)
  else if e.cfgEmpire && e.isCanonicalQuote then some 1
  else if e.cfgOrcaMainnet && e.pythOk then some 2
  else none

/-- Mirror of the v2.3 Width `require!` (`liq_manager.rs:7036-7047`). -/
def widthGateV23 (e : WidthEdge) : Bool :=
  (classifyTierV23 e).isSome && !(e.aOurs && e.bOurs) && decide (1000000 ≤ e.liquidity) &&
    decide (e.tickLower < e.tickUpper) && decide (e.tickLower ≤ e.tickCurrent) &&
    decide (e.tickCurrent < e.tickUpper)

/-- `handle_graph` tier selection: the pair's own core Depth pool skips classification
    (`liq_manager.rs:6986-6988`). -/
def graphTierV23 (isCorePool : Bool) (e : WidthEdge) : Option Nat :=
  if isCorePool then some 0 else classifyTierV23 e

/-- **THEOREM V23-2a (Width Gate Soundness)**: every accepted Width edge sits on an approved
    config (`12Nqk2jy` Empire or Orca `2LecshUw`), is not a duplicate `(asset, toroSOL)` pool,
    has `>= 1_000_000` active liquidity, and its position is strictly in range. -/
theorem v23_width_gate_sound (e : WidthEdge) (h : widthGateV23 e = true) :
    (e.cfgEmpire = true ∨ e.cfgOrcaMainnet = true) ∧ ¬ (e.aOurs = true ∧ e.bOurs = true) ∧
    1000000 ≤ e.liquidity ∧ e.tickLower ≤ e.tickCurrent ∧ e.tickCurrent < e.tickUpper := by
  unfold widthGateV23 at h
  simp only [Bool.and_eq_true, decide_eq_true_eq] at h
  obtain ⟨⟨⟨⟨⟨hs, hnd⟩, hl⟩, _⟩, hlc⟩, hcu⟩ := h
  refine ⟨?_, ?_, hl, hlc, hcu⟩
  · cases h1 : e.cfgEmpire <;> cases h2 : e.cfgOrcaMainnet <;> simp_all [classifyTierV23]
  · cases h1 : e.aOurs <;> cases h2 : e.bOurs <;> simp_all

/-- **THEOREM V23-2b (Live Depth Cranks Cannot Brick)**: the core Depth pool path is assigned
    tier 0 for EVERY config, so the new config gate never touches live `handle_graph DEPTH`. -/
theorem v23_depth_path_config_independent (e : WidthEdge) : graphTierV23 true e = some 0 := rfl

/-- Live mainnet Width edge (read-only audit, 2026-12-02): pair `DnNSoB1K` external bridge position
    in Whirlpool `BDVSAJqj` on config `2JFwRaPC` (Empire, fee authority `12Nqk2jy`), counterparty
    `3Sa4PBbW` (verified member), pool liquidity `102_515_193`, position `[16720, 17240]`,
    current tick `18696`. Exactly one side is ours (toroSOL), order-agnostic. -/
def liveEdge_DnNSoB1K_BDVSAJqj : WidthEdge :=
  { cfgEmpire := true, cfgOrcaMainnet := false, isMember := true, crossTwapOk := true,
    isCanonicalQuote := false, pythOk := false, aOurs := false, bOurs := true,
    liquidity := 102515193, tickLower := 16720, tickUpper := 17240, tickCurrent := 18696 }

/-- **THEOREM V23-2c (Live Edge Witness)**: the only live Width edge passes the config and tier
    checks (tier 0) but is rejected by the new in-range rule, so the keeper must skip
    out-of-range Width candidates (Depth is unaffected by Theorem V23-2b). -/
theorem v23_live_width_edge_config_ok_but_oor_rejected :
    classifyTierV23 liveEdge_DnNSoB1K_BDVSAJqj = some 0 ∧
    widthGateV23 liveEdge_DnNSoB1K_BDVSAJqj = false := by
  decide

end ToroFormal.V23Hardening
