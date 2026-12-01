# Design

## Risk policy and enforcement

The shared contract lives in `mtx-core`, allowing sidecars to implement private
policy without linking the kit or runtime. `RiskPolicy` supplies judgment;
`RiskEnforcer` supplies deterministic budget admission and reservations.
Private operators choose limits and strategy allocations. Public infrastructure
implements their enforcement, accounting and audit interfaces.

Hosted live strategies share a durable fee authority in `live::risk`. RPC and
TPU clients are wrapped below the desk, covering orders and cancellations.
The runtime verifies the signed message and payer before reserving all three
fee scopes atomically. Strategies cannot bypass the wrapper through raw sends.
Existing mandate planning and observed-position enforcement remain in place.

The initial snapshot is synced and atomically installed once. Subsequent
admissions append bounded, sequenced, checksummed events and sync the log before
transport. Recovery replays the log and validates accounting totals. A separate
lifetime lock serializes writers. Missing logs and torn records refuse recovery.
Any uncertain write stops further admission until recovery. The journal binds
reservations to signatures and message digests and retains unresolved outcomes.
The [contracts](CONTRACTS.md) define limits, commands and recovery semantics.

This release adds shared fee risk, not full portfolio valuation. Pool hosting
remains shadow-only. [RFD 0009](rfd/0009-shared-execution-risk.md) tracks the
broader engine and [RFD 0008](rfd/0008-live-pool-execution.md) the pool launch gates.
[ADR 0005](adr/0005-shared-fee-admission.md) records this boundary.

## Resource budget

Hosted admission verifies the signed message and consumes a fresh local evidence
snapshot. Background refresh quotes a blockhash and base signature fee, reads the
balance and reconciles receipts. It runs at most once per 250 ms per strategy;
reads have deadlines, no refresh work queues up, and stale evidence denies sends.
The supported fee calculation uses checked integer arithmetic. It refuses unknown
fee shapes. [ADR 0007](adr/0007-cache-risk-evidence.md) explains the boundary.

The ledger holds at most 4096 records and 128 configured scopes of each kind.
Its snapshot read is capped at 8 MiB. Admission and settlement never clone the
ledger. Maintained totals are independently checked during recovery. A durable
append still precedes transmission. Measure that sync on the deployment disk;
local arithmetic measurements do not establish end-to-end latency.

Other runtime flows are documented in [the sidecar interface](sidecar.md) and
[the transaction layer](tx-layer.md).

The ignored durable and warmed-admission benchmarks separate storage latency
from full gate latency. Select the ledger filesystem explicitly with `TMPDIR`;
a memory-backed temporary directory does not measure durable storage. Signing,
background refresh and transport are excluded from the warmed-gate measurement.
Deployment evidence belongs to each operator. Durability remains mandatory;
no transaction is released before reservation commit.
