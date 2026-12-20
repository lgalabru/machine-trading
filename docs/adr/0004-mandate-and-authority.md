# ADR 0004: Mandate and execution authority

Status: accepted · Living design
Updated: 2026-12-20

## Context

A model proposal, UI button or transport fallback must not become a second
route around mandate checks and shared wallet budgets.

## Decision

The host admits actions under explicit caller-supplied policy. All hosted
transports share fee admission. Admission reserves portfolio, wallet and
strategy budgets durably before transmission. Missing, stale or inconsistent
evidence refuses admission. Unknown transaction outcomes retain reservations.

Control holds compose; clearing an operator hold cannot clear an accounting
fault. Host exits use explicitly reserved capability and still obey budgets,
balances and faults. Human inbox responses and operator context are advisory.
Neither can rewrite the mandate or grant signing authority.

## Evidence and scope

The mandate defines allowed instruments and exposure; shared fee admission
accounts for network and priority-fee budgets. These are related but distinct
checks. A fill-side audit cannot establish valuation limits without valuation
evidence. A recorded prediction trace can satisfy its supported policy scope
without granting live submission authority.

Hosted admission uses fresh cached fee/balance evidence outside the send path
and reserves before transport. Missing scope or inconsistent configuration
refuses live startup/admission. A finalized failed transaction still consumes
fees. Receipt uncertainty retains the reservation. The
[strategy lifecycle](0003-strategy-lifecycle.md) owns operational recovery and
explains why a restart cannot replenish budgets.

### The journal and the send

A reservation is applied and synced to the risk event log before its
transaction goes to any transport. The log (`risk/wal.rs`) is written in
place into zeros already synced to disk, through one handle the store keeps
open, so an append syncs only its data, not the file's size or extents: on
a validator's disk a growing append took 45 µs at the median and 711 at p99,
in place 21 and 85 (2026-12-20). Zeros after the last event end the log;
anything else that isn't a whole event still refuses recovery, and an
append refuses a log removed or replaced at its path. A clean stop cuts the
zeros off, so a runtime from before reads the log.

A send may ask to return once admitted and handed over
(`SubmissionContext::returns_at_dispatch`; the reactive desk does): the
transport then runs on the runtime that made the risk transport, at most 16
such at once, and its answers are recorded in the risk book from there, as
they would be inline. A delivery observation only moves an execution's phase
and never a reservation's resolution, which only a receipt or an expiry
proof settles; a settled or expired record ignores it. Exits always wait.

Admission counts a wallet's unresolved sends from its fee ledger's
pending reservations, one per unresolved record (`State::validate_records`
proves the two agree on every open and checkpoint), not by scanning every
retained record; debug builds still check it against the scan.

The ledger is checkpointed off the send path. The risk refresher, four
times a second, begins a checkpoint when one is due (every 1,024 events
or 8 MiB): it clones the state under the lock, then validates, writes and
syncs the snapshot on a blocking thread outside it (15 ms for 6.8 MB on a
mainnet node), then, under the lock again, replaces the log with one
holding only the events appended meanwhile (`Store::rotate`, from the log's
frame index). A crash before the new log leaves the old one, which holds
every event; after it, the new one holds every event the snapshot lacks;
either recovers to the same state. A failed snapshot write fails the
store closed. A send checkpoints inline only once the log is four times
past due, never while a snapshot is being written, so a stalled refresher
can't let the log grow past its bounds. The log is opened against the
store's sequence: one that starts past it or ends short of it refuses.

A pool of fee reservations taken ahead of sends, drawn without a journal
write on the send path, was approved and not built: once the append was in
place, a live admission spent about 250 µs, of which the journal write is
about 20 and the reservation's own checks and apply the rest, and a drawn
reservation's binding to its signature would still need journaling for
exact recovery, or else a crash would have to charge unbound reservations
in full. RFD 0008 records the numbers.

Raising `transaction_fee_lamports_max` (for example so a large opportunity
can bid in proportion) also needs `exit_reserve.fee_lamports` to cover the
reserved exit slots at the new ceiling: the migration is refused otherwise
("exit fee reserve must cover reserved slots at the transaction ceiling"),
because an exit must still fit after ordinary sends have used the rest.

### How many sends a wallet may have unresolved

A wallet's fee reservation is also its lease. By default a wallet has one
unresolved transaction at a time: the next send waits for the previous one's
finalized receipt or expiry proof. An operator may raise that, per wallet, with
`wallet_pending_max` (1 through `WALLET_PENDING_MAX`, 8, and never above
`pending_max`). Overlapping sends stay safe because each unresolved send of a
round-trip wallet holds its policy's whole input in the settlement mint, at
worst: a new send is admitted only if the finalized holding covers its own
input on top of every unresolved one's, and the inventory a strategy quotes
from is reported net of them, so two sends never count the same tokens. Each
transaction keeps its own fee reservation, blockhash and receipt or expiry
proof, and settles independently, in any order. Inventory-cycle wallets keep
one: their receipts settle a cost basis in order. Setup still requires a wallet
with nothing unresolved. Changing the bound is a fee migration (hold,
`risk_configure`, release), like any other change to the configuration.

### Which value the drawdown limit reads

`max_drawdown_usd` bounds a loss, so it must read the strategy's results, not
its wallet's price. A perp strategy's desk reports the drawdown of its marked
account value, and the enforcer reads that. A strategy on pools that settles
in one asset is held to it on its **net result in that asset** (trading minus
failure costs, from exact execution flows), valued in USD at the step's mark
for SOL and at par for USDC and USDT. Funding conversions are capital and a
move in the settlement asset's own price is not the strategy's loss, so
neither counts. A settlement asset the runtime has no trusted price for is not
held to the limit from results; the mandate's other limits and the fee
budgets still apply. The fields and their computation are in the
[strategy lifecycle](0003-strategy-lifecycle.md#results-in-the-settlement-asset).

## Extension rules

New transports and venues must use the same authority boundary. Add a supported
observation or policy to the shared contract and its failure-path tests before
claiming enforcement. Never implement a weaker copy of the rule in the UI,
composer, Python executor or provider fallback. Supervisory proposals and human
approvals remain inputs to policy, not alternate signing paths.

## Consequences

Strategies sharing a payer must share one authority and ledger. Independent
state files or external wallet users are not coordinated by a process lock.
Fee accounting is not complete portfolio valuation. Unsupported policy evidence
must remain visible as incomplete or refused, never silently compliant.

## Implementation and verification

Read [`mandate.rs`](../../crates/core/src/mandate.rs),
[`risk`](../../crates/core/src/risk.rs),
[`hosted risk`](../../crates/runtime/src/live/risk/mod.rs),
[wire contracts](../../specs/contracts/live-risk.md) and
[sidecar commands](../../specs/reference/sidecar.md).
Run `just risk-check`; validator integration is a separate check.
