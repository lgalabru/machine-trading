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

## Transaction delivery recovery

Leader tracking and preconnection stay in the pinned Agave TPU client. A hosted
send reserves fee risk once, then retains its identical signed packet in a
bounded delivery controller. Queue acceptance starts observation, not a success
claim. Recovery uses refreshed leaders and an optional RPC fallback. The RPC
route disables its own retransmission queue so our attempt budget controls work.

We stop retransmitting after a processed observation or a negative validity
check, but keep observing until confirmation or the delivery deadline. Transient
RPC errors do not terminate observation. We never re-sign, automatically replace
an expired message or infer non-execution from elapsed wall time. The risk ledger
keeps unresolved reservations. See [delivery contracts](CONTRACTS.md#bounded-tpu-delivery)
and [ADR 0008](adr/0008-bounded-identical-transaction-delivery.md).

At the default eight attempts and fanout two, the upper payload per transaction
is about 20 KiB, excluding transport framing. The 256-controller ceiling retains
at most 308 KiB of wire packets plus decoded transactions and tasks. Status
polling has a worst-case ceiling of 640 requests per second at default cadence;
validity adds at most seven reads per transaction. The lower risk pending limit
also bounds hosted traffic. Network latency dominates recovery; the first TPU
enqueue performs no recovery RPC. Retry handles share storage and do not re-encode.

The hosted risk cache already sources confirmed RPC blockhashes. Direct TPU
clients now do too. Feed receipt time is not chain validity evidence. Richer
blockhash provenance and height metadata remain research work in RFD 0010;
this controller checks the exact signed hash rather than estimating expiry.

## Risk observability

The control status exposes bounded operational counters separately from the
synced fee ledger. The gate records admission outcomes under a short accounting
lock, with no telemetry I/O on submission. The background worker counts failed
evidence refresh or reconciliation cycles. Status derives pending count from the
bounded durable records. Monitoring failure cannot grant admission or release
exposure. Operators retain and analyze these observations in their private
sidecars. Counters identify their authority-open time because restart resets them.
