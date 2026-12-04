# RFD 0009: Shared execution risk with operator policy

State: discussion
Authors: Ludovic Galabru · Started: 2026-11-30

## Problem

Strategy-local checks cannot protect a wallet shared by concurrent strategies.
The existing planner caps order intentions and the runtime enforcer applies
mandate holds, but neither establishes complete live pool accounting.
[Live pool execution](0008-live-pool-execution.md) remains blocked.

We need an execution authority outside the strategy. The operator supplies
policy, while mtx owns mandatory enforcement and reconciliation.

## Sketch

The proposed path is strategy intentions, planning, risk admission and durable
reservation, transaction construction, final validation, signing, submission,
reconciliation. Every transport uses the same admission boundary.

Place reusable policy contracts and budget checks in `mtx-core`, with the
coordinator and durable journal in the runtime. Keep `Strategy::step` focused
on intentions. An operator implements a proposed `RiskPolicy::assess` trait
against immutable intent and portfolio snapshots. It returns a typed permit
or rejection reason, never a mutation of balances or mandate limits.
The initial generic trait and in-memory budget ledger are implemented.
Shared network-fee reservations now wrap hosted RPC and TPU sends.
Full portfolio valuation, inventory reservations and pool admission remain open.

A policy permit is necessary but insufficient. Mandatory mtx checks cannot be
overridden by a policy implementation. Checks apply at transaction, strategy,
wallet and operator portfolio scopes. Each scope can impose a tighter limit.
Independent processes sharing a wallet require one reservation authority or
transactional storage. An in-process mutex alone is insufficient.

Common helpers cover integer token amounts and lamports, checked arithmetic,
price collars, snapshot freshness, allowed assets and programs, exposure,
fee and tip ceilings, bounded order rates, and drawdown with external flows
accounted separately. Reject missing prices, stale snapshots, overflow and
unsupported transaction options. Do not silently clamp an atomic route.
Caller-supplied limits are validated at startup; there are no production
capital defaults.

Admission atomically checks aggregate settled plus reserved exposure and
creates a bounded reservation. Bind it to the exact transaction message,
policy version, state version and expiry. Any changed instructions, tip,
blockhash or route require revalidation. No RPC call occurs inside the
reservation lock. Batch account reads and bound their timeout and size.

Persist the reservation and signed transaction identity before submission.
Track reserved, submitted, uncertain and reconciled states explicitly.
An RPC acknowledgement is not a fill. A timeout retains exposure and maximum
cost until chain evidence resolves it. Repeated receipts are idempotent.
Failed processed transactions still incur measured fees. Expiry alone cannot
release a transaction that may have landed. Recovery reconciles the journal
before allowing new risk. Bound pending records and stop admission when full.

Provide hierarchical holds for a strategy, wallet and entire operator.
A strategy cannot clear an operator hold. Halt blocks new risk; cancellation
and verified risk reduction have separate admission rules and cost budgets.
A kill switch does not undo an already submitted Solana transaction.
Do not equate flattening with a safe or guaranteed operation.

The public interface exposes reason codes, reservation IDs, snapshot slots,
policy versions, signatures and measured costs. Private policies, thresholds,
wallet identities, signals and deployment evidence stay in the operator repo.
Benchmark reference strategies remain public.

## Open questions

- Define the exact types in `docs/CONTRACTS.md` before implementation. Exercise
  spot swaps, resting orders and atomic groups without reducing them to one
  ambiguous floating-point notional.
- Decide the durable store by testing concurrent admission and crash recovery.
  Measure admission latency separately from RPC and storage latency.
- Define commitment and reorganisation handling using deterministic receipt
  fixtures. Unknown outcomes must retain reservations.
- Specify valuation and external-flow accounting with deposits, withdrawals,
  missing prices and residual assets in tests.

## Risks

A trait without enforced sender integration gives false confidence. Raw
signer or transport access can bypass it. Keep signing authority behind the
runtime boundary, and document the trusted-process boundary explicitly.
Simulation is supporting evidence, not a guarantee of landing or profit.

## What we learned

- 2026-11-30: The working tree contains read-only wallet preflight and the
  runtime still refuses live pool strategies. Funding checks do not establish
  persistent balances, cost accounting or aggregate admission.
- 2026-11-30: [Research](../RESEARCH.md#automated-trading-risk-controls-2026-11-30)
  supports independent pre-trade controls, post-trade monitoring and granular
  kill switches. Durable reservations are our adaptation to asynchronous
  chain outcomes.

- 2026-11-30: ADR 0005 implements the shared fee authority and durable recovery.
  The broader proposal remains in discussion. Network fees are not a substitute
  for token inventory, tips, external-flow accounting or mark-to-market losses.

## Delivery gates

1. Specify the contract and implement deterministic common checks with
   synthetic fixtures, including stale data, overflow and equality boundaries.
2. Integrate atomic reservation into every hosted sender. Test simultaneous
   strategies competing for the last available budget and attempted bypasses.
3. Implement journal recovery and receipt accounting. Test crashes before and
   after send, duplicate receipts, failed transactions and unknown outcomes.
4. Integrate operator policy privately. Replay identical intents through shadow
   and live admission on a funded local fork. Preserve the live pool guard
   until accounting and enforcement pass end-to-end failure tests.

## Performance requirement, 2026-11-30

Extremely fast admission is a release requirement, not a later optimization.
The current fee implementation is a correctness baseline and does not meet it.
Its sequential RPC reads and whole-snapshot writes are not the intended hot path.

Initial engineering targets are p99 under 50 microseconds for pure policy checks
and under 1 millisecond for durable admission on the deployment hardware. These
are acceptance targets, not measured guarantees. Transport latency is separate.

Measure policy evaluation, contention, durable admission and transport separately.
Report p50, p95, p99 and maximum latency under concurrent strategies, increasing
journal occupancy, slow storage and stale data. Use release builds on the target
filesystem. A fast median must not hide long pauses or unbounded queues.

The proposed hot path consumes validated, versioned account and fee evidence
maintained off the send path. Stale or missing evidence refuses admission.
Receipt reconciliation and snapshot compaction run independently. A bounded
append-only journal with group commit replaces whole-snapshot rewrites, subject
to crash tests. Transactions cannot reach transport before their reservation is
durable. Group commit needs a maximum wait, not only a batch-size trigger.

`durable_admission_latency_distribution`, an ignored runtime test, measures the
current disk admission baseline at low and higher journal occupancy. Run it with
`--release --ignored --nocapture`; debug results are not release performance.
This benchmark is an initial measurement, not the complete latency acceptance suite.

### 2026-11-30: Append-only admission

ADR 0006 replaces snapshot-per-admission persistence with bounded durable events.
Budget totals are maintained incrementally and checked against reservations during
recovery. Admission and settlement no longer clone the ledger. Fee and balance
RPC requests run concurrently. Reconciliation still precedes admission.

The same debug benchmark measured last-window p99 at 6.00 ms, compared with
29.97 ms for snapshot writes. This is local diagnostic evidence, not a release
or deployment guarantee. The durable-sync target and removal of synchronous
network calls remain unmet. No group commit or automatic compaction is present.

The optimized build measured first-window p50 4.04 ms and p99 6.92 ms;
last-window p50 4.07 ms and p99 6.04 ms over the same 1024 admissions.
The similarity to debug results is consistent with durable storage dominating.
This measures only admission, excluding RPC, signing and transport, on the local
development filesystem. It does not satisfy the provisional 1 ms target.

### 2026-11-30: Cached hosted admission and filesystem selection

ADR 0007 moves hosted fee, balance and receipt reads into background refresh.
The warmed-path test asserts that submission and blockhash retrieval make no
reader calls. A real-validator test compares local fees with RPC and verifies
that the background reconciler settles a submitted transaction.

`warmed_admission_latency_distribution` measures signature verification, cached
fee checks, reservation and durable sync, with a mock transport. Signing,
refresh and network delivery are outside the timing. Select the ledger filesystem
explicitly with `TMPDIR=/path/on/the/ledger/filesystem`; `/tmp` can be tmpfs and
cannot establish durable-storage performance. Run both ignored latency tests
with `--release --ignored --nocapture`.
