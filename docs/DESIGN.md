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

Admission performs bounded signature verification, one fee RPC and one balance
RPC, plus at most one finalized receipt RPC. Each request has a 10-second bound.
The ledger holds at most 4096 records and 128 configured scopes of each kind.
Its snapshot read is capped at 8 MiB. Network round trips and synchronous durable
storage dominate this path; CPU arithmetic is integer-only. Reservation totals
are maintained incrementally and independently recomputed during recovery.
Admission no longer clones or rewrites the ledger. Fee and balance requests run
concurrently. End-to-end latency still includes RPC and requires measurement
on deployment hardware. [ADR 0006](adr/0006-append-risk-events.md) records the
storage change.

Other runtime flows are documented in [the sidecar interface](sidecar.md) and
[the transaction layer](tx-layer.md).

The owner requires extremely fast execution. The implementation above remains a
correctness baseline, not a performance-approved release. RFD 0009 specifies the
hot-path redesign and measurement requirements. Durability remains mandatory;
latency must not be reduced by releasing transactions before reservation commit.
