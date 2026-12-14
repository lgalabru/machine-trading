# RFD 0009: Proving strategy invariants

State: adopted ([ADR 0003](../adr/0003-strategy-lifecycle.md#the-strategy-interface))
Authors: opus · Started: 2026-12-12

Outcome, 2026-12-13: the experiment's finding (float rounding is what the
solver can't bound, exact units are what it proves in seconds) became the
strategy interface itself. A `Strategy` now steps over exact units, its
`Intents` keep the cap as each line is added, and its reads are declared as
watches; ADR 0003 describes it. The sections below are the experiment as it
ran, on the float interface it replaced; the planner proofs they describe
were removed with it, and `crates/addons/kit/src/decide/proofs.rs` states the same
promises over `Intents`.

## Problem

A trader writes a [`Strategy`](../../crates/addons/kit/src/decide/mod.rs) and tests it
on the markets they thought of. The bugs that cost money are on the markets
they didn't think of: a buy limit a thousand times the mark, a quote whose
bid is above its ask, a strategy still adding risk on the last step or after
its drawdown is used up, a panic on a book with no ask.

Two layers can keep a strategy sound, and they answer different questions:

- **The kit's promises.** `plan_sheet` cuts every order so the position stays
  within the mandate's cap even if every resting order fills, and a
  reduce-only line never grows or flips the position. Every strategy relies
  on these, whatever it writes. They are proved once, by the kit, for
  everyone.
- **The strategy's own rules.** What the strategy *meant* is out of the
  planner's reach. The planner sends a well-capped buy at an absurd limit,
  or a new position on the last step. Only the author can say which of
  those are bugs, so the kit gives them a way to say so and check it.

## Sketch

### Kit promises, proved with Kani

Every order the planner sends on a book or a pool is sized by one pure
function, `Ledger::fit` (cut to the cap's room, then, for a reduce-only
line, to what can't grow the position), and a target's market orders by
`target_slice`; the planner then counts what it sent in its ledger. The
promises hold for a sheet of any length if they hold for one order against
any ledger, so
[`crates/addons/kit/src/strategy/proofs.rs`](../../crates/addons/kit/src/strategy/proofs.rs)
(`cfg(kani)`) states them there, over every ledger in range (caps,
positions and counts up to 1e12 base units) and every size a line can ask,
the infinities and negatives included. Their status on 2026-12-12 is in
[What we learned](#what-we-learned):

- `a_buy_never_passes_the_cap`, `a_sell_never_passes_the_cap`: an order
  sent is finite, no larger than asked, and `position + resting on its side
  + size ≤ cap`, within a relative 1e-12 for rounding. Unresolved: the
  solver didn't finish.
- `a_reduce_only_order_never_passes_flat`: a reduce-only buy, counted after
  every earlier buy and resting bid fills, leaves the position at or below
  flat; a reduce-only sell, at or above. Proved.
- `only_reduce_only_orders_are_cut_to_flat`: any other line is cut to the
  cap and nothing else. Proved.
- `a_target_slice_never_overshoots`: a target's market order is positive,
  at most a slice, and at most what is left to trade. Fails: a real
  counterexample.

Run with `cargo kani -p mtx-addon-kit --no-default-features`. No dependency: Kani
is a cargo subcommand, and `[lints.rust]` declares `cfg(kani)` so ordinary
builds stay warning-free. That the planner applies `fit`'s size to its
ledger (a taking order to the position, a resting one to its side, a cancel
clearing both) is the planner's unit tests' job, not the proofs'.

### Strategy rules, checked with `mtx_kit::verify`

[`crates/addons/kit/src/verify.rs`](../../crates/addons/kit/src/verify.rs) is plain code,
built for every target the kit builds for:

- `Rules`: the most lines on a sheet, a price band around the mark, no
  growth with no drawdown room, no new risk on the last step, no target past
  the cap. A sheet is always checked well-formed: finite numbers, amounts at
  least zero, prices above zero, uncrossed quotes and ranges, shares in
  range.
- `check_sheet(market, orders, rules) -> Result<(), Violation>`: the first
  violation, by line. A plain function, usable from an ordinary test, a
  property test or a Kani harness.
- `check_strategy(make, domain, rules, seed, cases)`: steps fresh strategies
  through markets drawn from a `Domain` (mark, cap and spread ranges, a
  drawdown limit a third of the steps are drawn past, steps per session)
  with a fixed seed, checks every sheet, and returns the case, step and
  market of the first violation. The same seed replays it. The generator is
  a dozen lines of SplitMix64 rather than proptest, so a strategy crate
  needs no new dependency to use it.

### Later steps, not built

- `any_market(domain)` and a `verify_strategy!` macro that writes a Kani
  harness from a `Domain` and `Rules`: a trader's whole `step` explored over
  the domain, not sampled.
- `verify_inductive!` with a `StateInvariant` trait: any state where
  `holds()`, any market, one step, and `holds()` still. The only way to say
  something about every step of every session rather than the first few.
- A worked harness on one public reference strategy.

## Open questions

- **Can the cap itself be proved?** The cap proof didn't finish in over an
  hour (below). Resolved by running it under Bitwuzla, or over integer lots;
  if neither finishes, the cap stays covered by the planner's unit and
  property tests, and the RFD says so.
- **Should Kani run in CI?** The proofs that finish take from a tenth of a
  second to a quarter of an hour each on a laptop (below). Resolved by
  timing them on a CI runner: under half an hour together, a nightly job;
  more, on demand before a release.
- **What should the target slicing do at the edge?** See the counterexample
  below. Resolved by the owner choosing a fix; the proof then passes as
  written.
- **Are these the right rules?** Resolved by running `check_strategy` over the
  public reference bots under `bench/` and over sheets agents wrote in
  benchmark trials: a rule that never fires, or fires on sound sheets, goes.
- **Can a trader's `step` be proved, not just sampled?** Resolved by writing
  the `verify_strategy!` harness for one reference strategy and measuring
  it. Strategies on `exp`, `ln`, `sqrt` or `powf` are expected to be out of
  reach: CBMC models them poorly.
- **Determinism.** Comparing two clones' sheets needs `Strategy + Clone` and
  `Orders: PartialEq`. Is that worth a bound on the trait's users?

## Risks

- A proof is only as strong as its harness. The proofs are about one order
  against one ledger; that the planner threads the ledger through the sheet
  correctly, rolls back a refused atomic group, and applies participation is
  checked by unit tests, not proved.
- Float tolerance: the proofs allow a relative 1e-12 past the cap for
  rounding. The mandate's audit allows 1e-9 base units absolute; at caps
  above 1,000 base units the proof's tolerance is the looser of the two.
- `check_strategy` samples. A passing run says the rules held on the draws,
  not that they hold.

## What we learned

**2026-12-12.** First experiment, on branch `feat/kani-strategy-proofs`.

- Kani 0.68 (CBMC 6.11) installs with `cargo install --locked
  kani-verifier && cargo kani setup` and builds `mtx-kit
  --no-default-features` and `mtx-core` unchanged.
- **Proving `plan_sheet` whole doesn't work.** A harness over a symbolic
  market and one symbolic line ran 30 minutes without an answer. With the
  notes' `format!` and `refused_groups` stubbed out and one line of a fixed
  kind, CBMC still spent over 20 minutes in symbolic execution without
  reaching the solver: the intent goes through `Orders`'s `Vec`, so its kind
  is no longer a constant and every one of the planner's 19 arms is
  explored, with their `String` clones, `Vec` growth and `BTreeMap` nodes.
- **Proving the arithmetic works.** Moving the sizing into `Ledger::fit` and
  `target_slice` (behaviour unchanged: the kit's 300 tests and the notes'
  exact text pass) made the proofs small. On an Apple-silicon laptop:
  `only_reduce_only_orders_are_cut_to_flat` 0.1 s,
  `a_reduce_only_order_never_passes_flat` 86 s, `a_target_slice_never_overshoots`
  974 s to a counterexample. The lesson for the kit and for traders is the
  same: keep the arithmetic that matters in small pure functions.
- **Rounding bounds are what a SAT solver finds hardest.** The cap proof
  asks that `position + bids + ((cap − position) − bids) ≤ cap` up to a
  relative 1e-12: a bound on accumulated rounding over four symbolic
  doubles. It ran 71 minutes with a tolerance summing all seven ledger
  fields, and 48 minutes split by side with a three-term tolerance, without
  an answer; both were stopped. The reduce-only proof looks alike but
  finishes in 86 s: its sum cancels exactly (`s + (−s)`), so there is no
  rounding to bound. Next to try: a solver with a floating-point theory
  (Bitwuzla through `#[kani::solver(bin = "bitwuzla")]`), or stating the
  cap's room in the integer lots the venues trade in, where the bound is
  exact.
- **A real counterexample.** `target_slice` sends `floor(m / min_trade) ·
  min_trade`, and the division can round up to a whole number: with 1.662
  left and a `min_trade` of 0.001, it sends 1.6620000000000001. Through the
  public API, a target of 1.662 under a cap of 1.662 with `min_trade` 0.001
  plans a market buy of 1.6620000000000001: one unit in the last place past
  the cap, with no note. The same arithmetic is on `main`. At these sizes it
  is far inside the mandate audit's 1e-9 tolerance; at 1e9 base units the
  overshoot is about 1e-7, past it. Not fixed here: the fix (recheck the
  product against what is left, or count in whole `min_trade`s as
  integers) is a behaviour change to decide on its own.

**2026-12-13.** Exact units, and the interface they led to.

- **The same arithmetic in integer lots** (`i128` ledgers over bounded
  `u64` counts, no tolerance in the assertion): the buy-side cap proof
  verified in 5.8 s, the sell side in 2.6 s, reduce-only in 0.6 s, against
  over an hour without an answer in floats.
- **Kani caught a bug in the integer port within 30 s**: a target slice
  floored to whole `min_trade`s and then cut to the slice, so a slice not
  itself a multiple was sent as is. A unit test had passed with the wrong
  value. Cutting to the slice before flooring fixed it.
- **Division by a decimal constant is the next cost.** Proving a symbolic
  64-bit quotient and remainder (`target_slice` in lots) ran 18 minutes
  without an answer; the price band (`mark · (10,000 ± bps) / 10,000`) ran
  30 minutes. A power-of-two scale is a shift: `Fraction` (Q32.32) exists
  for that, and the slicing in the new sheet uses no division.
- **Proof bounds must cover the sheet's capacity.** The first sheet's
  proofs failed only on unwinding assertions: comparing a sheet copies its
  fixed line array, a loop as long as the capacity. The harnesses now
  unwind past `LINES_MAX`.
- **Kamino does the same in production**: `U68F60` fixed point stored as
  `*_sf` bits, and every conversion back to token amounts names its
  rounding (12 `to_ceil`, 12 `to_floor` in klend). Solanalib models it at
  the spec layer (`Numeric/Fraction.lean`).


**2026-12-13, later.** The proofs on the shipped sheet (`decide/proofs.rs`,
unwound past its 32 lines), on an Apple-silicon laptop:

- `a_target_never_passes_itself` found a real bug in 345 s: a target paced
  to zero lots a step returned `Ok(0)`, a success that sent nothing. It is
  now a refusal (`Refusal::ZeroSize`).
- `a_reduce_only_take_never_passes_flat`, after two arbitrary lines, ran
  CBMC out of memory after 12 minutes of symbolic execution: no answer, no
  counterexample. Next: one arbitrary line before it, or Kani's function
  contracts on `Ledger::fit` so the sheet's other paths aren't re-explored.
- `a_fraction_rounds_the_way_it_says` timed out at 40 minutes: a symbolic
  64 × 64-bit product is, like division, a large circuit.
- `a_band_never_rounds_looser` timed out at 30 minutes on the decimal
  division, as on the first sheet.
- `a_sheet_never_passes_the_cap`, over three arbitrary lines: no answer before
  the run's two-hour limit; stopped.

The lesson stands and sharpens: integer ledgers prove in seconds when the
harness reaches them directly (the spike), and the sheet's surrounding
machinery (copies of a 32-line array, every order kind's path) is what
costs. Proving the sheet whole needs contracts per function, not one
harness over everything.

**2026-12-14.** Proving a strategy's step, not only the kit's promises.
`mtx_kit::prove` and `prove_step!` draw any perp and moment in a `Domain`
and any state where `holds()` is true, then check that one step doesn't
panic, keeps `holds()` and keeps the author's `Rules` (`decide::rules`:
a price band around the mark, no new risk on the last step or with no
drawdown room left), with `kani::cover!` showing the step can both place
intents and not. From any state that holds, one step is every step of
every session in the domain. First measurements, on the tutorial's dip
buyer (`bots/first-strategy/src/proofs.rs`), on an x86-64 server
(AMD EPYC 9555P, 1.1 TB) in Docker with Kani 0.68:

- The first harness unrolled every loop to the intents' 32-line capacity:
  an 11-million-step program that ran CBMC out of memory on a 64 GB
  laptop. A proved step now places at most `LINES_PROVED` (4) lines,
  checked and then assumed, and loops unwind to a small bound with
  unwinding assertions on.
- **Proved** with CaDiCaL (the default) in 81 minutes and about 180 GB:
  the dip buyer's step without its log line keeps a 5% band, never
  panics and keeps `holds()`, every check succeeding and both covers
  satisfied.
- Bitwuzla, an SMT solver that reasons about machine words rather than
  bits, settled every property check of the same harness in 15 to 21
  minutes and 7 GB, with or without the log line, but answered ERROR,
  undecided, on the two unwinding assertions (the target's pacing loop and
  the rules' loop over the lines): fast evidence, not a proof by itself.
  Kissat took 83 GB and gave no answer in two hours.
- The step with its log line (a price formatted through `f64`) made no
  progress in 30 minutes under CaDiCaL on the laptop; Bitwuzla handles it
  as fast as without. Formatting is what makes a step expensive to prove.

`mtx bot verify` (`crates/cli/src/verify/`) runs these harnesses with a
deadline each, reads every result into proved, counterexample, no answer
or vacuous, replays a counterexample for its values, and has an agent
explain it read-only; `--init` scaffolds the harnesses for a strategy.

Next: the last-step rule on the dip buyer (expected to fail: it buys a dip
on the last step), a verified contract for the kit's `target` so each
strategy's proof doesn't re-explore its pacing, and harnesses for
strategies that watch more than a perp.
