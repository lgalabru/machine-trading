# RFD 0010: Strategies written and proved in Lean

State: parked
Authors: opus · Started: 2026-12-12

## Problem

Kani proves what a Rust strategy does within bounds: a few steps, a few
lines, a symbolic market of fixed shape. Lean's kernel proves statements for
every input and every step, and a Lean program compiled with `lean-svm`
(`~/Coding/lean-svm`, the `lgalabru` compiler) carries a proof that the
deployed sBPF bytes compute its definition. Could a strategy be written in
Lean, proved there, and run as mtx runs strategies today?

## Sketch

The strategy interface of [ADR 0003](../adr/0003-strategy-lifecycle.md#the-strategy-interface)
already has the shape a Lean definition needs: a total, pure step over
bounded integers and fixed-size values.

```lean
def step : State → (m : Market) → State × SafeSheet m
-- SafeSheet m: a sheet whose worst case stays within m's cap, by its type
```

- **Off-chain:** compile the step with `lean-svm --certify` to one sBPF
  program; the host runs it in an embedded SVM with the market as a packed
  account and the sheet as return data. Deterministic, metered in compute
  units, replayable byte for byte.
- **On-chain:** the same program inside a trade's own transaction, reading
  the pool or book accounts directly, so the decision and the mandate's
  check happen on the exact state the trade executes against. A guard that
  can only revert (profit at least a floor, position within a cap) is the
  smallest useful case: in a revert-protected bundle a failed guard costs
  nothing.

## Open questions

- **Signed integers.** The compiler lowers `UInt8` to `UInt64`, `Bool` and
  `Nat` only (`LeanSVM/Compiler/Lower.lean` refuses `Float`, `String`,
  `Array`). Positions and PnL need `Int64`, or sign and magnitude. Resolved
  by adding `Int64` to the compiler, or by a sign-magnitude port of one
  reference strategy that proves its cap.
- **The packed layout.** The exact-unit `Now`, `Perp` and `Intents` have
  fixed capacities already; is their layout stable enough to be an ABI? Resolved
  by a version-0 layout for perps that the Rust `Driver` and a Lean step
  both read.
- **Cost.** How many compute units a step takes, in the host's SVM and on
  chain. Resolved by measuring a ported reference strategy.
- **Statistics in fixed point.** Square roots, logarithms and moving
  averages need proved fixed-point versions. Solanalib's `Fraction`
  (`~/Coding/lean/Solanalib`, Q68.60 over `Nat`) is a start.

## Risks

- `lean-svm` is unaudited and research-only; its Lean front end
  (`Lower.lean`) is outside the certified pipeline.
- A second strategy language splits the kit's building blocks unless the
  Rust and Lean definitions are checked against each other.

## What we learned

**2026-12-12.** `lean-svm` compiles monomorphic Lean straight to sBPF v3
with no heap and certifies the emitted ELF against an executable model of
the Solana runtime (`~/Coding/lean-svm/ar`). Its strengths (integer
arithmetic, fixed-size account layouts, proved deployed bytes) match an
on-chain guard first and a strategy step second. The owner chose to make
Rust strategies correct and Kani-provable first (RFD 0009, now in ADR 0003)
and to return to Lean after.
