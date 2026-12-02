/-
  ToroFormal.LeanSvmProgram
  Real `aeyakovenko/lean-svm` (`import LeanSVM`) executable on-chain Solana sBPF
  verification kernel for `toro_protocol` v2.2!

  Implements zero-heap `SolanaM` handlers over `SvmState` memory using `LeanSVM.Math.mulDiv64`
  and `LeanSVM.Math.mulDiv64Ceil`, with machine-checked `SvmState` theorems proving:
  1. `svm_twap_gate_rejects_excess_dev`: TWAP deviation gate strictly rejects when
     `devBps > maxDevBps` and leaves `SvmState` 100% unchanged.
  2. `svm_wrap_preserves_floor_nav`: PR #694 `wrap` instruction strictly preserves/raises
     backing floor `newEscrow * oldSupply >= oldEscrow * newSupply` across `SvmState.mem`.
  3. `svm_unwrap_solvent_and_floor_monotonic`: PR #694 `unwrap` instruction is 100% solvent
     (`newEscrow <= oldEscrow`) and strictly floor-monotonic across `SvmState.mem`.
  4. `svm_waterfall_conserves_exact`: 60/40 waterfall instruction strictly conserves
     `proto + tip + creator + burn + addLiq == collected` across `SvmState.mem`.

  Account Data Layout (64 bytes, 8-byte aligned):
    [0..8]   escrow       : u64
    [8..16]  supply       : u64
    [16..24] protoAcc     : u64
    [24..32] tipAcc       : u64
    [32..40] creatorAcc   : u64
    [40..48] burnAcc      : u64
    [48..56] addLiqAcc    : u64
    [56..64] maxDevBps    : u64

  Zero `sorry`, zero user-defined axioms.
-/
import LeanSVM.Types
import LeanSVM.Runtime
import LeanSVM.Input
import LeanSVM.Math

open LeanSVM
open LeanSVM.Math

namespace ToroFormal.LeanSvmProgram

abbrev offEscrow     : UInt64 := 0
abbrev offSupply     : UInt64 := 8
abbrev offProto      : UInt64 := 16
abbrev offTip        : UInt64 := 24
abbrev offCreator    : UInt64 := 32
abbrev offBurn       : UInt64 := 40
abbrev offAddLiq     : UInt64 := 48
abbrev offMaxDevBps  : UInt64 := 56
abbrev vaultDataSize : UInt64 := 64

abbrev BPS_DENOM_U64 : UInt64 := 10000

/-- On-chain `SolanaM` 60/40 waterfall kernel mirroring `toro-common/src/math.rs::compute_fee_waterfall`. -/
def toroWaterfallStep (vault : AccountView)
    (collected protoBps tipBps creatorBps addLiqBps : UInt64) : SolanaM Unit := do
  SolanaM.require (protoBps <= 5000) Err.invalidArgument
  SolanaM.require (tipBps <= 250) Err.invalidArgument
  SolanaM.require (creatorBps <= 2000) Err.invalidArgument
  SolanaM.require (addLiqBps <= 10000) Err.invalidArgument
  let proto   ← mulDiv64 collected protoBps BPS_DENOM_U64
  let tip     ← mulDiv64 collected tipBps BPS_DENOM_U64
  let creator ← mulDiv64 collected creatorBps BPS_DENOM_U64
  let ded1    ← checkedAdd64 proto tip
  let ded     ← checkedAdd64 ded1 creator
  let rem     ← checkedSub64 collected ded Err.arithmeticOverflow
  let addLiq  ← mulDiv64 rem addLiqBps BPS_DENOM_U64
  let burn    ← checkedSub64 rem addLiq Err.arithmeticOverflow
  AccountView.writeDataU64 vault offProto proto
  AccountView.writeDataU64 vault offTip tip
  AccountView.writeDataU64 vault offCreator creator
  AccountView.writeDataU64 vault offBurn burn
  AccountView.writeDataU64 vault offAddLiq addLiq

/-- On-chain `SolanaM` PR #694 monotonic `wrap` kernel mirroring `wrap.rs::wrap_internal`. -/
def toroWrapStep (vault : AccountView) (actualIn baseWrapBps : UInt64) : SolanaM Unit := do
  SolanaM.require (actualIn > 0) Err.invalidArgument
  SolanaM.require (baseWrapBps <= 1000) Err.invalidArgument
  let escrow ← AccountView.readDataU64 vault offEscrow
  let supply ← AccountView.readDataU64 vault offSupply
  SolanaM.require (escrow > 0 && supply > 0) Err.arithmeticOverflow
  let wrapFee ← mulDiv64Ceil actualIn baseWrapBps BPS_DENOM_U64
  let netIn   ← checkedSub64 actualIn wrapFee Err.arithmeticOverflow
  SolanaM.require (netIn > 0) Err.invalidArgument
  let minted  ← mulDiv64 netIn supply escrow
  SolanaM.require (minted > 0) Err.invalidArgument
  let newEscrow ← checkedAdd64 escrow actualIn
  let newSupply ← checkedAdd64 supply minted
  AccountView.writeDataU64 vault offEscrow newEscrow
  AccountView.writeDataU64 vault offSupply newSupply

/-- On-chain `SolanaM` PR #694 solvent `unwrap` kernel mirroring `wrap.rs::unwrap_internal`. -/
def toroUnwrapStep (vault : AccountView) (amount unwrapFeeBps : UInt64) : SolanaM Unit := do
  SolanaM.require (amount > 0) Err.invalidArgument
  SolanaM.require (unwrapFeeBps <= 1000) Err.invalidArgument
  let escrow ← AccountView.readDataU64 vault offEscrow
  let supply ← AccountView.readDataU64 vault offSupply
  SolanaM.require (escrow > 0 && supply > 0 && amount <= supply) Err.arithmeticOverflow
  let gross ← mulDiv64 amount escrow supply
  SolanaM.require (gross > 0) Err.invalidArgument
  let effBps := if amount == supply then 0 else unwrapFeeBps
  let retained ← mulDiv64Ceil gross effBps BPS_DENOM_U64
  let netOut   ← checkedSub64 gross retained Err.arithmeticOverflow
  SolanaM.require (netOut > 0) Err.invalidArgument
  let newEscrow ← checkedSub64 escrow netOut Err.insufficientFunds
  let newSupply ← checkedSub64 supply amount Err.arithmeticOverflow
  AccountView.writeDataU64 vault offEscrow newEscrow
  AccountView.writeDataU64 vault offSupply newSupply

/-- On-chain `SolanaM` TWAP deviation gate mirroring `liq_manager.rs::verify_spot_vs_twap_guard`. -/
def toroTwapGate (vault : AccountView) (devBps : UInt64) : SolanaM Unit := do
  let maxDev ← AccountView.readDataU64 vault offMaxDevBps
  SolanaM.require (devBps <= maxDev) Err.invalidArgument

/-- Complete sBPF-compilable Solana entrypoint hardened with owner, writable, and size checks. -/
def entrypoint (input : Ptr) : SolanaM Unit := do
  let (vault, ix, progId) ← Input.parse1 input
  SolanaM.require (← AccountView.isWritable vault) Err.invalidAccountData
  SolanaM.require (← pubkeyEq (AccountView.ownerPtr vault) progId) Err.illegalOwner
  SolanaM.require ((← AccountView.dataLen vault) == vaultDataSize) Err.invalidAccountData
  SolanaM.require (ix.len >= 1) Err.invalidInstructionData
  let disc ← loadU8 ix.ptr 0
  if disc == 0 then
    SolanaM.require (ix.len >= 41) Err.invalidInstructionData
    let collected  ← loadU64 ix.ptr 1
    let protoBps   ← loadU64 ix.ptr 9
    let tipBps     ← loadU64 ix.ptr 17
    let creatorBps ← loadU64 ix.ptr 25
    let addLiqBps  ← loadU64 ix.ptr 33
    toroWaterfallStep vault collected protoBps tipBps creatorBps addLiqBps
  else if disc == 1 then
    SolanaM.require (ix.len >= 17) Err.invalidInstructionData
    let actualIn    ← loadU64 ix.ptr 1
    let baseWrapBps ← loadU64 ix.ptr 9
    toroWrapStep vault actualIn baseWrapBps
  else if disc == 2 then
    SolanaM.require (ix.len >= 17) Err.invalidInstructionData
    let amount       ← loadU64 ix.ptr 1
    let unwrapFeeBps ← loadU64 ix.ptr 9
    toroUnwrapStep vault amount unwrapFeeBps
  else if disc == 3 then
    SolanaM.require (ix.len >= 9) Err.invalidInstructionData
    let devBps ← loadU64 ix.ptr 1
    toroTwapGate vault devBps
  else
    SolanaM.fail Err.invalidInstructionData

/-! ### Monadic & Memory Disjointness Helpers for `SolanaM` -/

private theorem bind_ok {α β : Type} {m : SolanaM α} {f : α → SolanaM β}
    {s s' : SvmState} {b : β} (h : (m >>= f) s = .ok b s') :
    ∃ a s1, m s = .ok a s1 ∧ f a s1 = .ok b s' := by
  change SolanaM.bind m f s = .ok b s' at h
  unfold SolanaM.bind at h
  cases hm : m s with
  | err c st => rw [hm] at h; cases h
  | ok a s1 => rw [hm] at h; exact ⟨a, s1, rfl, h⟩

private theorem require_ok {cond : Bool} {err : UInt64} {s s' : SvmState} {u : Unit}
    (h : SolanaM.require cond err s = .ok u s') : cond = true ∧ s = s' := by
  unfold SolanaM.require at h
  cases cond
  · simp [SolanaM.fail] at h
  · simp [SolanaM.pure] at h; exact ⟨rfl, h⟩

private theorem checkedAdd64_ok_toNat {a b r : UInt64} {s s' : SvmState}
    (h : checkedAdd64 a b s = .ok r s') :
    r.toNat = a.toNat + b.toNat ∧ s = s' := by
  unfold checkedAdd64 at h
  rcases bind_ok h with ⟨_, s1, hr, hp⟩
  have ⟨hcond, hs1⟩ := require_ok hr
  subst hs1
  dsimp only [Pure.pure, SolanaM.pure] at hp
  cases hp
  have hov : a + b ≥ a := of_decide_eq_true hcond
  have hle : a.toNat ≤ (a + b).toNat := UInt64.le_iff_toNat_le.mp hov
  have hlt : a.toNat + b.toNat < 2 ^ 64 := by
    rcases Nat.lt_or_ge (a.toNat + b.toNat) (2 ^ 64) with hlt | hge
    · exact hlt
    · exfalso
      have hwrap : (a + b).toNat = a.toNat + b.toNat - 2 ^ 64 := by
        rw [UInt64.toNat_add]
        have hb := b.toNat_lt
        have ha := a.toNat_lt
        have hlt2 : a.toNat + b.toNat - 2 ^ 64 < 2 ^ 64 := by omega
        have heq : a.toNat + b.toNat = (a.toNat + b.toNat - 2 ^ 64) + 2 ^ 64 := by omega
        conv => lhs; rw [heq]
        rw [Nat.add_mod_right, Nat.mod_eq_of_lt hlt2]
      have hb := b.toNat_lt
      omega
  exact ⟨by rw [UInt64.toNat_add, Nat.mod_eq_of_lt hlt], rfl⟩

private theorem checkedSub64_ok_toNat {a b r err : UInt64} {s s' : SvmState}
    (h : checkedSub64 a b err s = .ok r s') :
    b.toNat ≤ a.toNat ∧ r.toNat = a.toNat - b.toNat ∧ s = s' := by
  unfold checkedSub64 at h
  rcases bind_ok h with ⟨_, s1, hr, hp⟩
  have ⟨hcond, hs1⟩ := require_ok hr
  subst hs1
  dsimp only [Pure.pure, SolanaM.pure] at hp
  cases hp
  have hge : a ≥ b := of_decide_eq_true hcond
  exact ⟨UInt64.le_iff_toNat_le.mp hge, UInt64.toNat_sub_of_le a b hge, rfl⟩

private theorem readDataU64_ok {v off val : UInt64} {s s' : SvmState}
    (h : AccountView.readDataU64 v off s = .ok val s') :
    val = s.readU64 (v + ABI.accDataOffset + off) ∧ s = s' := by
  unfold AccountView.readDataU64 rawLoadU64 at h
  cases h
  exact ⟨by rw [UInt64.add_assoc], rfl⟩

private theorem writeDataU64_ok {v off val : UInt64} {s s' : SvmState} {u : Unit}
    (h : AccountView.writeDataU64 v off val s = .ok u s') :
    s' = s.writeU64 (v + ABI.accDataOffset + off) val := by
  unfold AccountView.writeDataU64 rawStoreU64 at h
  cases h
  rw [UInt64.add_assoc]

private theorem u64_slot_bound {d k : UInt64} {N : Nat}
    (hNoWrap : d.toNat + N < 2 ^ 64) (hk : k.toNat + 8 ≤ N) :
    d + k ≤ 0xFFFFFFFFFFFFFFF7 := by
  have hlt : d.toNat + k.toNat < 2 ^ 64 := by omega
  have hadd : (d + k).toNat = d.toNat + k.toNat := by
    rw [UInt64.toNat_add, Nat.mod_eq_of_lt hlt]
  have hmax : (0xFFFFFFFFFFFFFFF7 : UInt64).toNat = 2 ^ 64 - 9 := by decide
  exact UInt64.le_iff_toNat_le.mpr (by omega)

private theorem u64_slot_disj_gt {d r w : UInt64} {N : Nat}
    (hNoWrap : d.toNat + N < 2 ^ 64) (hw : w.toNat + 8 ≤ N) (hlt : r.toNat + 8 ≤ w.toNat) :
    (d + w) + 8 ≤ (d + r) ∨ (d + r) + 8 ≤ (d + w) := by
  right
  have hrLt : d.toNat + r.toNat < 2 ^ 64 := by omega
  have hr8Lt : d.toNat + r.toNat + 8 < 2 ^ 64 := by omega
  have hwLt : d.toNat + w.toNat < 2 ^ 64 := by omega
  have h8 : (8 : UInt64).toNat = 8 := rfl
  have hrAdd : (d + r).toNat = d.toNat + r.toNat := by
    rw [UInt64.toNat_add, Nat.mod_eq_of_lt hrLt]
  have hr8Add : (d + r + 8).toNat = d.toNat + r.toNat + 8 := by
    rw [UInt64.toNat_add, hrAdd, h8, Nat.mod_eq_of_lt hr8Lt]
  have hwAdd : (d + w).toNat = d.toNat + w.toNat := by
    rw [UInt64.toNat_add, Nat.mod_eq_of_lt hwLt]
  exact UInt64.le_iff_toNat_le.mpr (by omega)

private theorem read_after_write_gt {s : SvmState} {d r w val : UInt64} {N : Nat}
    (hNoWrap : d.toNat + N < 2 ^ 64) (hw : w.toNat + 8 ≤ N) (hlt : r.toNat + 8 ≤ w.toNat) :
    (s.writeU64 (d + w) val).readU64 (d + r) = s.readU64 (d + r) :=
  SvmState.readU64_writeU64_disjoint s (d + w) (d + r) val
    (u64_slot_disj_gt hNoWrap hw hlt)
    (u64_slot_bound hNoWrap hw)
    (u64_slot_bound hNoWrap (by omega))

/-! ### Machine-Checked `SvmState` Formal Verification Proofs -/

/-- **SVM THEOREM 1 (`toroTwapGate` Exact Fail-Closed Rejection & State Preservation)**:
    Whenever `devBps > s.readU64 (vault + ABI.accDataOffset + offMaxDevBps)`,
    `toroTwapGate` ALWAYS fails with `Err.invalidArgument` and leaves `SvmState` untouched! -/
theorem svm_twap_gate_rejects_excess_dev
    (vault devBps : UInt64) (s : SvmState)
    (hexceed : devBps > s.readU64 (vault + ABI.accDataOffset + offMaxDevBps)) :
    SolanaM.runEntry (toroTwapGate vault devBps) s = (Err.invalidArgument, s) := by
  unfold SolanaM.runEntry toroTwapGate AccountView.readDataU64 rawLoadU64
  unfold SolanaM.require SolanaM.fail
  simp only [Bind.bind, SolanaM.bind]
  rw [← UInt64.add_assoc]
  have hnotle : ¬ (devBps ≤ s.readU64 (vault + ABI.accDataOffset + offMaxDevBps)) := by
    have hlt := UInt64.lt_iff_toNat_lt.mp hexceed
    intro hle
    have := UInt64.le_iff_toNat_le.mp hle
    omega
  simp [hnotle]

/-- **SVM THEOREM 2 (`toroWrapStep` Machine-Checked PR #694 Floor Monotonicity Over `SvmState`)**:
    For ANY `SvmState` (`stackSp >= 16`) and non-wrapping vault header (`data[0..16]`),
    whenever `toroWrapStep vault actualIn baseWrapBps s = .ok () s'`:
    - `newEscrow = oldEscrow + actualIn` (exact, zero u64 wrap)
    - **PR #694 Monotonic Backing Floor**:
      `newEscrow.toNat * oldSupply.toNat >= oldEscrow.toNat * newSupply.toNat`! -/
theorem svm_wrap_preserves_floor_nav
    (vault actualIn baseWrapBps : UInt64) (s s' : SvmState)
    (hsp : 16 ≤ s.stackSp.toNat)
    (hDataNoWrap : (vault + ABI.accDataOffset).toNat + 16 < 2 ^ 64)
    (hok : toroWrapStep vault actualIn baseWrapBps s = .ok () s') :
    let d := vault + ABI.accDataOffset
    let oldEsc := s.readU64 (d + offEscrow)
    let oldSup := s.readU64 (d + offSupply)
    let newEsc := s'.readU64 (d + offEscrow)
    let newSup := s'.readU64 (d + offSupply)
    newEsc.toNat = oldEsc.toNat + actualIn.toNat ∧
    newEsc.toNat * oldSup.toNat ≥ oldEsc.toNat * newSup.toNat := by
  dsimp only
  unfold toroWrapStep at hok
  rcases bind_ok hok with ⟨_, s1, h1, hok⟩; have ⟨_, hs1⟩ := require_ok h1; subst hs1
  rcases bind_ok hok with ⟨_, s2, h2, hok⟩; have ⟨_, hs2⟩ := require_ok h2; subst hs2
  rcases bind_ok hok with ⟨oldEsc, s3, h3, hok⟩; have ⟨holdEsc, hs3⟩ := readDataU64_ok h3; subst hs3
  rcases bind_ok hok with ⟨oldSup, s4, h4, hok⟩; have ⟨holdSup, hs4⟩ := readDataU64_ok h4; subst hs4
  rcases bind_ok hok with ⟨_, s5, h5, hok⟩; have ⟨_, hs5⟩ := require_ok h5; subst hs5
  rcases bind_ok hok with ⟨wrapFee, s6, h6, hok⟩
  have ⟨_, _, hsp6, _⟩ := mulDiv64Ceil_ok_spec actualIn baseWrapBps BPS_DENOM_U64 wrapFee s s6 (by omega) h6
  have hsp6Ge8 : 8 ≤ s6.stackSp.toNat := by
    rcases hsp6 with heq | heq
    · rw [heq]; omega
    · rw [heq]
      have hle : (8 : UInt64) ≤ s.stackSp := UInt64.le_iff_toNat_le.mpr (by change 8 ≤ s.stackSp.toNat; omega)
      rw [UInt64.toNat_sub_of_le _ _ hle]
      change s.stackSp.toNat - 8 ≥ 8; omega
  rcases bind_ok hok with ⟨netIn, s7, h7, hok⟩; have ⟨_, hnetEq, hs7⟩ := checkedSub64_ok_toNat h7; subst hs7
  rcases bind_ok hok with ⟨_, s8, h8, hok⟩; have ⟨_, hs8⟩ := require_ok h8; subst hs8
  rcases bind_ok hok with ⟨minted, s9, h9, hok⟩
  have ⟨_, hmintedEq, _, _⟩ := mulDiv64_ok_spec netIn oldSup oldEsc minted s6 s9 hsp6Ge8 h9
  rcases bind_ok hok with ⟨_, s10, h10, hok⟩; have ⟨_, hs10⟩ := require_ok h10; subst hs10
  rcases bind_ok hok with ⟨newEsc, s11, h11, hok⟩; have ⟨hnewEscEq, hs11⟩ := checkedAdd64_ok_toNat h11; subst hs11
  rcases bind_ok hok with ⟨newSup, s12, h12, hok⟩; have ⟨hnewSupEq, hs12⟩ := checkedAdd64_ok_toNat h12; subst hs12
  rcases bind_ok hok with ⟨_, s13, h13, h14⟩
  have hs13 := writeDataU64_ok h13
  have hs'  := writeDataU64_ok h14
  subst hs' hs13 holdEsc holdSup
  rw [read_after_write_gt hDataNoWrap (by decide) (by decide),
      SvmState.readU64_writeU64_same, SvmState.readU64_writeU64_same,
      hnewEscEq, hnewSupEq]
  refine ⟨rfl, ?_⟩
  let E := (s.readU64 (vault + ABI.accDataOffset + offEscrow)).toNat
  let S := (s.readU64 (vault + ABI.accDataOffset + offSupply)).toNat
  have hdiv : E * minted.toNat ≤ netIn.toNat * S := by
    rw [Nat.mul_comm E minted.toNat, hmintedEq]
    exact Nat.div_mul_le_self _ _
  have hnetLe : netIn.toNat * S ≤ actualIn.toNat * S :=
    Nat.mul_le_mul_right S (by omega)
  have hL : (E + actualIn.toNat) * S = E * S + actualIn.toNat * S := Nat.add_mul _ _ _
  have hR : E * (S + minted.toNat) = E * S + E * minted.toNat := Nat.mul_add _ _ _
  change (E + actualIn.toNat) * S ≥ E * (S + minted.toNat)
  omega

/-- **SVM THEOREM 3 (`toroUnwrapStep` Machine-Checked Solvency & Floor Monotonicity Over `SvmState`)**:
    Whenever `toroUnwrapStep vault amount unwrapFeeBps s = .ok () s'` succeeds:
    1. Solvency: `newEscrow.toNat <= oldEscrow.toNat` (ZERO underflow!).
    2. Supply conservation: `newSupply.toNat = oldSupply.toNat - amount.toNat`.
    3. PR #694 Monotonic Backing Floor:
       `newEscrow.toNat * oldSupply.toNat >= oldEscrow.toNat * newSupply.toNat`! -/
theorem svm_unwrap_solvent_and_floor_monotonic
    (vault amount unwrapFeeBps : UInt64) (s s' : SvmState)
    (hsp : 16 ≤ s.stackSp.toNat)
    (hDataNoWrap : (vault + ABI.accDataOffset).toNat + 16 < 2 ^ 64)
    (hok : toroUnwrapStep vault amount unwrapFeeBps s = .ok () s') :
    let d := vault + ABI.accDataOffset
    let oldEsc := s.readU64 (d + offEscrow)
    let oldSup := s.readU64 (d + offSupply)
    let newEsc := s'.readU64 (d + offEscrow)
    let newSup := s'.readU64 (d + offSupply)
    newEsc.toNat ≤ oldEsc.toNat ∧
    newSup.toNat = oldSup.toNat - amount.toNat ∧
    newEsc.toNat * oldSup.toNat ≥ oldEsc.toNat * newSup.toNat := by
  dsimp only
  unfold toroUnwrapStep at hok
  rcases bind_ok hok with ⟨_, s1, h1, hok⟩; have ⟨_, hs1⟩ := require_ok h1; subst hs1
  rcases bind_ok hok with ⟨_, s2, h2, hok⟩; have ⟨_, hs2⟩ := require_ok h2; subst hs2
  rcases bind_ok hok with ⟨oldEsc, s3, h3, hok⟩; have ⟨holdEsc, hs3⟩ := readDataU64_ok h3; subst hs3
  rcases bind_ok hok with ⟨oldSup, s4, h4, hok⟩; have ⟨holdSup, hs4⟩ := readDataU64_ok h4; subst hs4
  rcases bind_ok hok with ⟨_, s5, h5, hok⟩; have ⟨h5t, hs5⟩ := require_ok h5; subst hs5
  have hamtLe : amount.toNat ≤ oldSup.toNat := by
    simp only [Bool.and_eq_true, decide_eq_true_eq] at h5t
    exact UInt64.le_iff_toNat_le.mp h5t.2
  rcases bind_ok hok with ⟨gross, s6, h6, hok⟩
  have ⟨_, hgrossEq, _, _⟩ := mulDiv64_ok_spec amount oldEsc oldSup gross s s6 (by omega) h6
  rcases bind_ok hok with ⟨_, s7, h7, hok⟩; have ⟨_, hs7⟩ := require_ok h7; subst hs7
  rcases bind_ok hok with ⟨retained, s8, _, hok⟩
  rcases bind_ok hok with ⟨netOut, s9, h9, hok⟩; have ⟨_, hnetEq, hs9⟩ := checkedSub64_ok_toNat h9; subst hs9
  rcases bind_ok hok with ⟨_, s10, h10, hok⟩; have ⟨_, hs10⟩ := require_ok h10; subst hs10
  rcases bind_ok hok with ⟨newEsc, s11, h11, hok⟩; have ⟨hnetLeEsc, hnewEscEq, hs11⟩ := checkedSub64_ok_toNat h11; subst hs11
  rcases bind_ok hok with ⟨newSup, s12, h12, hok⟩; have ⟨_, hnewSupEq, hs12⟩ := checkedSub64_ok_toNat h12; subst hs12
  rcases bind_ok hok with ⟨_, s13, h13, h14⟩
  have hs13 := writeDataU64_ok h13
  have hs'  := writeDataU64_ok h14
  subst hs' hs13 holdEsc holdSup
  rw [read_after_write_gt hDataNoWrap (by decide) (by decide),
      SvmState.readU64_writeU64_same, SvmState.readU64_writeU64_same,
      hnewEscEq, hnewSupEq]
  refine ⟨by omega, rfl, ?_⟩
  let E := (s.readU64 (vault + ABI.accDataOffset + offEscrow)).toNat
  let S := (s.readU64 (vault + ABI.accDataOffset + offSupply)).toNat
  have hgrossMul : gross.toNat * S ≤ amount.toNat * E := by
    rw [hgrossEq]; exact Nat.div_mul_le_self _ _
  have hnetMul : netOut.toNat * S ≤ E * amount.toNat := by
    have h1 := Nat.le_trans (Nat.mul_le_mul_right S (by omega : netOut.toNat ≤ gross.toNat)) hgrossMul
    rwa [Nat.mul_comm amount.toNat E] at h1
  have hEq1 : (E - netOut.toNat) * S + netOut.toNat * S = E * S := by
    rw [← Nat.add_mul, Nat.sub_add_cancel hnetLeEsc]
  have hEq2 : E * (S - amount.toNat) + E * amount.toNat = E * S := by
    rw [← Nat.mul_add, Nat.sub_add_cancel hamtLe]
  change (E - netOut.toNat) * S ≥ E * (S - amount.toNat)
  omega

/-- **SVM THEOREM 4 (`toroWaterfallStep` Machine-Checked Exact 60/40 Conservation Over `SvmState`)**:
    Whenever `toroWaterfallStep vault collected protoBps tipBps creatorBps addLiqBps s = .ok () s'`
    succeeds on any non-wrapping vault account (`data[16..56]`), the 5 written `u64` fields in `s'.mem`
    satisfy exact conservation with ZERO atom leak and ZERO u64 wrap:
    `proto + tip + creator + burn + addLiq == collected`! -/
theorem svm_waterfall_conserves_exact
    (vault collected protoBps tipBps creatorBps addLiqBps : UInt64) (s s' : SvmState)
    (hDataNoWrap : (vault + ABI.accDataOffset).toNat + 56 < 2 ^ 64)
    (hok : toroWaterfallStep vault collected protoBps tipBps creatorBps addLiqBps s = .ok () s') :
    let d := vault + ABI.accDataOffset
    (s'.readU64 (d + offProto)).toNat +
    (s'.readU64 (d + offTip)).toNat +
    (s'.readU64 (d + offCreator)).toNat +
    (s'.readU64 (d + offBurn)).toNat +
    (s'.readU64 (d + offAddLiq)).toNat = collected.toNat := by
  dsimp only
  unfold toroWaterfallStep at hok
  rcases bind_ok hok with ⟨_, s1, h1, hok⟩; have ⟨_, hs1⟩ := require_ok h1; subst hs1
  rcases bind_ok hok with ⟨_, s2, h2, hok⟩; have ⟨_, hs2⟩ := require_ok h2; subst hs2
  rcases bind_ok hok with ⟨_, s3, h3, hok⟩; have ⟨_, hs3⟩ := require_ok h3; subst hs3
  rcases bind_ok hok with ⟨_, s4, h4, hok⟩; have ⟨_, hs4⟩ := require_ok h4; subst hs4
  rcases bind_ok hok with ⟨proto, s5, _, hok⟩
  rcases bind_ok hok with ⟨tip, s6, _, hok⟩
  rcases bind_ok hok with ⟨creator, s7, _, hok⟩
  rcases bind_ok hok with ⟨ded1, s8, h8, hok⟩; have ⟨hded1, hs8⟩ := checkedAdd64_ok_toNat h8; subst hs8
  rcases bind_ok hok with ⟨ded, s9, h9, hok⟩; have ⟨hded, hs9⟩ := checkedAdd64_ok_toNat h9; subst hs9
  rcases bind_ok hok with ⟨rem, s10, h10, hok⟩; have ⟨hdedLe, hrem, hs10⟩ := checkedSub64_ok_toNat h10; subst hs10
  rcases bind_ok hok with ⟨addLiq, s11, _, hok⟩
  rcases bind_ok hok with ⟨burn, s12, h12, hok⟩; have ⟨haddLe, hburn, hs12⟩ := checkedSub64_ok_toNat h12; subst hs12
  rcases bind_ok hok with ⟨_, sa, ha, hok⟩; have hsa := writeDataU64_ok ha
  rcases bind_ok hok with ⟨_, sb, hb, hok⟩; have hsb := writeDataU64_ok hb
  rcases bind_ok hok with ⟨_, sc, hc, hok⟩; have hsc := writeDataU64_ok hc
  rcases bind_ok hok with ⟨_, sd, hd, he⟩;  have hsd := writeDataU64_ok hd
  have hse := writeDataU64_ok he
  subst hse hsd hsc hsb hsa
  rw [read_after_write_gt hDataNoWrap (by decide) (by decide),
      read_after_write_gt hDataNoWrap (by decide) (by decide),
      read_after_write_gt hDataNoWrap (by decide) (by decide),
      read_after_write_gt hDataNoWrap (by decide) (by decide),
      SvmState.readU64_writeU64_same,
      read_after_write_gt hDataNoWrap (by decide) (by decide),
      read_after_write_gt hDataNoWrap (by decide) (by decide),
      read_after_write_gt hDataNoWrap (by decide) (by decide),
      SvmState.readU64_writeU64_same,
      read_after_write_gt hDataNoWrap (by decide) (by decide),
      read_after_write_gt hDataNoWrap (by decide) (by decide),
      SvmState.readU64_writeU64_same,
      read_after_write_gt hDataNoWrap (by decide) (by decide),
      SvmState.readU64_writeU64_same,
      SvmState.readU64_writeU64_same]
  omega

end ToroFormal.LeanSvmProgram
