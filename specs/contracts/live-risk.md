# Live Risk contracts

## PumpSwap proposal boundary

There is no PumpSwap execution API in this revision. The
[proposed venue profile](../venues/pump.md) uses existing mandate
v0.3.0 references and limits. The
[synthetic example](../examples/pumpswap-bounded-position.json)
tests parsing and auditing; it is not a runtime configuration.
No quote-age, slippage or per-order spending fields are added to the
mandate. The adapter's typed input and output contract must be recorded
here before implementation, following
[RFD 0001](../../docs/rfd/0001-venue-execution-parity.md).


## Risk policy and budget enforcement

`mtx_core::risk::RiskPolicy<Context>::assess` takes an immutable caller-defined
context and returns `Result<(), Rejection>`. The rejection type belongs to the
implementation. Policies must terminate promptly without I/O.
`risk_checks::AllOf` composes policies without an override path.
`risk_checks::check_price` checks integer price collars and slot freshness,
including future observations and exact boundary equality.

`RiskEnforcer::new(Budget, pending_max)` requires explicit integer units and
capacity. `reserve` applies mandatory budget and hold checks before policy,
then reserves under exclusive mutable access. `Reservation` is opaque and
scoped to its originating enforcer. `reconcile` consumes a reservation once.
Unknown outcomes retain it. Actual consumption exceeding the reservation
latches an accounting fault. Operator resume cannot clear that fault.
Serialized ledgers require `validate` before use.


## Hosted fee admission

`control.risk` takes `mtx_core::risk::FeeRiskConfig`:

- `state`: the durable ledger path, with an existing parent directory.
- `portfolio_fee_lamports`: aggregate fee budget for this ledger's lifetime.
- `transaction_fee_lamports_max`: maximum network fee per transaction.
- `pending_max`: maximum unresolved reservations, from 1 through 4096.
- `wallets`: explicit payer public keys mapped to fee budgets in lamports.
- `strategies`: explicit runtime strategy names mapped to fee budgets.
- `wallet_pending_max` (optional): payer public keys mapped to how many
  unresolved transactions each may have at once, 1 through 8 and at most
  `pending_max`. A wallet absent from it has one.

No field has a production allocation default. Missing configuration or a
missing scope refuses live strategy startup. Shadow strategies remain usable.
Limits are cumulative, not daily. Restart, strategy removal and reinstallation
do not reset them. Configuration drift on an existing ledger is refused.
The existing mandate still governs permitted instruments and strategy exposure.

The guarded chain verifies the signed transaction and payer. Hosted admission
calculates the supported message fee from fresh blockhash-bound evidence and
checks native SOL after settled costs and pending fee reservations. Explicit
uncached clients request the exact message fee from RPC. It atomically reserves portfolio, wallet and strategy budgets.
A synced reservation event precedes both RPC and TPU transmission.
TPU fallback stays inside the guarded transport. No lock is held over network I/O.

Only finalized receipts release reservations. Confirmed receipts and transport
acknowledgements are insufficient. Failed finalized transactions count their
fees. Duplicate receipts are idempotent; conflicting receipts are refused.
Timeouts, cancellation and missing receipts retain the full reservation.
A bounded, rotating receipt check runs in the hosted background refresh.
Explicit uncached clients check a receipt before subsequent admission.
There is no timer-based release of a transaction that may have landed.

The ledger retains at most 4096 signature records and accepts snapshots up
to 8 MiB. Background maintenance retires settled, expired records while preserving
paid totals. If retained evidence fills capacity, additional sends are refused. A storage fault stops writes
until restart and recovery. A missing snapshot beside an existing authority
lock is refused, rather than treated as a new budget. Operators retain the ledger and investigate
unresolved evidence; deleting it or switching its path resets accounting and
is not a supported recovery procedure. Checkpoints do not reset budgets or
authorize configuration changes. See [fee ledger maintenance](#fee-ledger-maintenance).


## Control socket

- `{"command":"risk_status"}` returns `{"reply":"risk","risk":...}`.
  It includes paid, reserved and limit lamports and effective holds for the
  portfolio, wallets and strategies, plus record capacity.
- `{"command":"risk_hold","held":true}` durably blocks new fee admission.
- `{"command":"risk_hold","held":false}` clears only the operator hold.

The CLI exposes `mtx live risk-status`, `risk-hold` and `risk-resume` through
its existing socket selection. These are additive commands. Existing clients
receive a new reply only when requesting risk status.

An operator fee hold blocks ordinary admission. Explicitly reserved host exits
may pass that hold, but never bypass faults, balances or total budgets. The kill
command holds admission before attempting supported exits.
Neither control can recall an already submitted transaction.


## Scope and trust boundary

Fee admission accounts for network and priority fees. Finalized economic
receipts retain wallet flows, and inventory profiles account for tracked lots.
Unclassified movement is not automatically identified as rent, tips or profit.
These records do not establish complete portfolio valuation. Live pool hosting
requires one explicit round-trip or inventory profile and funded setup.

With a wallet's pending bound above one, a round-trip send is admitted only
while the wallet has fewer unresolved transactions than its bound and its
finalized settlement-mint holding covers the policy's `input_atoms_max` for the
new send plus every unresolved one. Inventory reads for that wallet answer net
of those reservations. With the default bound of one, a send and an inventory
read both wait for the wallet's previous transaction to resolve.

All strategies sharing a payer must use one authority and state file. The
process lock prevents concurrent writers to that ledger; it does not coordinate
independent state files, other machines or external wallet users. Native
balances come from a trusted RPC and can change after observation. Missing
or inconsistent evidence denies admission. Operator configuration, native
runtime code, storage and RPC are trusted; the wasm strategy is not.


## Durable event format

Version 2 uses one initial snapshot and a sibling `.wal` event log under the
same lifetime `.lock`. Each admission, receipt and hold appends a sequenced,
checksummed frame and syncs before success. The log is limited to 16384 events,
each at most 1024 payload bytes. Restart rejects missing logs, corrupt frames,
torn tails and version 1 snapshots. Preserve the snapshot and log together;
there is no automatic migration, truncation or reset. Checksums detect corruption,
not malicious replacement of trusted storage.


## Hosted evidence cache

Hosted strategies use a background refresh every 250 ms. Balance evidence expires
one second after the refresh starts. Blockhash/base-fee quotes are bounded to
eight entries and two seconds. The transaction builder receives a quoted hash;
admission rejects an unknown hash. Settled costs since the observation and all
outstanding reservations reduce the usable balance. Failed refresh invalidates
the cache. No fee, balance, blockhash or receipt RPC is made during warmed hosted
admission. Transport may still use RPC according to its configured transport.

Supported fee calculation covers legacy/v0 transaction signatures and compute
budget price/limit instructions, with integer upward rounding, and a v1
transaction's signatures and the priority fee its config states (its
ComputeBudget instructions configure nothing). Priced compute
requires an explicit nonzero limit at most 1400000. Duplicate or unknown compute
instructions, precompiles, durable nonces and unresolved program IDs are refused.
`GuardedChain::new` retains exact-message synchronous checks for explicit callers;
`GuardedChain::cached` owns the hosted refresh lifecycle and returns a `Result`.
It refuses unknown scopes and a missing async runtime before spawning work.


## Bounded TPU delivery

`TpuConfig.delivery: DeliveryConfig` accepts `deadline_ms`, `retry_ms`,
`attempts_max` and `rpc_fallback`. Missing fields default to 75000, 400, 8 and
true. Valid ranges are 100..=75000 ms, 100..=5000 ms and 1..=16 attempts.
Unknown fields and invalid bounds fail configuration before listeners start.
A configured TPU that fails startup refuses live sends; it cannot silently
bypass the delivery policy through the plain RPC client. These are delivery bounds, not blockhash
lifetime estimates. `attempts_max=1` disables recovery submissions.

`TpuChainClient::new` no longer takes a feed blockhash cache. Its direct hash
read uses confirmed RPC. Hosted `GuardedChain` continues to supply a background
quoted hash without a submission-path RPC. No retry changes that signed hash.

Both send methods reserve one of 256 shared delivery permits before submitting.
A packet is at most 4,096 bytes for a v1 transaction (SIMD-0385), the format
the runtime builds, and 1,232 bytes for legacy and v0. Its TPU wire encoding is retained once; retries
clone a byte handle. `send` returns on queue acceptance and reports the eventual
outcome through `Event::Fate`. Queue acceptance is not network delivery.

The observation window starts after the initial submission, which may use a
one-second RPC fallback when the TPU queue refuses. Each later attempt checks
`isBlockhashValid` at confirmed commitment. Unknown validity suppresses that
attempt; false validity stops retries but not observation. A processed status
also stops retries. Success and execution failure require confirmed commitment.
Transient observation errors remain unresolved and are retried within the window.

With fallback enabled, recovery attempt two uses the configured RPC even when
the initial TPU enqueue succeeded. Later attempts use refreshed TPU leaders.
RPC submissions set `maxRetries=0`. Attempt counts include failed submissions;
fanout can send each TPU attempt to multiple leaders. All individual recovery
RPCs time out after one second, bounded further by the observation deadline.
No new attempt starts at or after that deadline. Already transmitted packets
cannot be recalled. A deadline, invalid hash or cancelled waiter never releases
a fee reservation; finalized receipt reconciliation remains authoritative.


## Risk observation counters

`FeeRiskStatus.monitoring` is optional for wire compatibility with older runtimes.
It reports an authority-open timestamp, admission calls, admitted and refused
calls, transport response errors, background evidence/reconciliation errors, and
the last bounded refusal diagnostic. It also reports pending count/capacity,
transaction fee ceiling and storage-fault state. Counters saturate and reset on
restart; durable fee accounting and reservations do not reset. A transport error
can represent an unknown outcome. These counters do not count TPU retransmissions
or establish successful execution. Shadow strategies bypass live admission.

### Supervisory decision proposals

`risk::decision` separates slow decision sources from deterministic admission.
A `DecisionSource<Observation>` returns one fixed-size `Proposal` or an error.
An observation remains operator-defined. The source has no signing, transport,
or mutable ledger capability through this interface. The caller owns timeouts.

`Proposal` binds an agent identity, monotonic sequence, evidence digest, policy
revision, target and closed `Action` to an expiry. `ProposalGate::check` checks
these against a trusted `DecisionContext` and explicit `Permissions`. It returns
an opaque `CheckedProposal` or a typed `DecisionRejection`. A checked proposal
is not a transaction approval. The caller must durably consume its sequence
before execution, under the same lock as the check. Runtime fee admission and
venue-specific semantic validation remain mandatory. No action raises limits,
clears faults, resumes trading or accepts arbitrary transactions.

### Fee ledger maintenance

The snapshot records its applied WAL sequence. Checkpoint publication precedes
atomic WAL replacement; recovery skips already applied events and refuses gaps.
Settled records with a recorded recent blockhash may be retired only after a
finalized-bank expiry check. Cumulative paid totals remain in per-scope archives.
Legacy records without blockhash evidence and unresolved reservations remain.
Maintenance never resets budgets, holds or accounting faults.

### Host position exits

`Seat::reduce_position` is distinct from ordinary taking. Its default refuses.
An implementation must enforce reduction at the venue and wait for confirmation.
`PhoenixTrader::execute_confirmed` ignores the ordinary dispatch preference and
uses the existing guarded chain's confirmed send path. Host cancellation uses
that path. `WasmBot::flatten` validates finite position/price inputs, submits one
reduce-only order and reads the resulting position. A partial fill, stale nonzero
read, unknown outcome or failed read returns an error; none means flat.

### Reserved host exits

`FeeRiskConfig.exit_reserve` is optional and defaults to absent. When present,
`fee_lamports` and `pending` reserve headroom in every configured portfolio,
wallet and strategy scope. The fee floor also applies to observed native balance.
Normal admission preserves that headroom. A host-only exit transport may use it
while an operator hold is active, but never bypasses a storage/accounting fault,
the total budget, per-transaction fee ceiling or native balance checks.

The runtime gives this transport only to trusted host cancellation and native
reduce-only builders. Guest strategy order submission retains the ordinary
transport. The exit transport shares the existing evidence refresher and durable
authority. This capability is not selected by a guest-supplied flag or an agent
proposal. No exit reserve is enabled without explicit operator configuration.

`Kill` also durably holds shared fee admission, stopping ordinary sends from an
already-running step. Strategy `Resume` does not clear that shared hold; an
operator must explicitly clear it through `RiskHold`. Lifecycle holds are synced
before host exit attempts. An exit error preserves the hold and is not proof that
nothing changed. `NotPersisted` reports a failure to establish durable state.

### Economic receipt accounting

`risk::accounting::Settlement` records integer native and token balance changes
from a finalized receipt. Network fees and native movement before fees are
separate. Transfers, margin deposits, tips and rent are not silently classified
as trading costs. The enclosing authority deduplicates by reserved signature and
settlement digest and persists economic and fee accounting atomically.

`FeeRiskStatus.accounting` is an optional bounded summary. Missing means
unavailable. Retained account balances describe touched accounts at their last
receipt slots, not a complete wallet scan. Conflicting same-slot balances are
ambiguous. They never supply available credit or authorize live trading.

`FeeRiskStatus.inventory` contains finalized declared wallet balances and
freshness/error evidence. `tokens` includes account, mint, decimal-string `atoms`
and frozen state. `native_lamports_exact` is the exact decimal string alongside
the legacy numeric native amount. Neither field implies venue positions or USD
valuation. Missing token accounts are absent, not reported as initialized.

`control.inventory_rpc_url` defaults to the main endpoint. No account index is
needed. One thread batches up to 100 addresses per request, at most 128 wallets
and 63 token accounts per wallet. Requests never split a wallet across banks.
The polling pass has a ten-second deadline. Unsupported layouts fail closed.
`control.balance_polling.active_interval_ms` defaults to 500, bounded 250..5000.
`idle_interval_ms` defaults to 60000, bounded active interval..3600000.
The command channel and subscription count are bounded at 128. Dropping the
watch receiver unsubscribes. Declared accounts remain available to idle polls.
The runtime declares setup target and funding ATAs for live deployments.
Changed balances persist; restart freshness requires a new observation.
Native fee admission uses the same cache with a stricter one-second age limit.
A balance bank older than the latest settled receipt refuses admission. Fee
settlements after a cache read are subtracted before reservation. Configuring
active polls slower than one second can therefore suspend fee admission.

`control.receipt_rpc_url` optionally routes finalized receipt reads to a separate
history-capable endpoint. It does not change submission or balance reads. The
operator must configure an endpoint for the same cluster. Errors retain pending
reservations and invalidate admission evidence.

`RiskConfigure { expected_sequence, config }` changes explicit fee ceilings and
exit reserves while the authority is held with no unresolved reservations.
It preserves costs, signatures, faults and scope ownership. Wallet scopes and
the ledger path cannot change, and no strategy scope can be dropped or renamed;
a new strategy scope may be added, with an empty budget of its configured
limit. The caller must update its external launch config to
match before restart; mismatched startup configuration fails closed. This does
not allocate capital, transfer funds, change the charter or resume execution.

Phoenix host flattening additionally calls `recovery_after`: the last exit must
finalize successfully, and a finalized Hawkeye view at `minContextSlot` no earlier
than the exit must report zero position and no position-or-order presence for
the expected asset. Failed, stale or unsupported proof returns an error. Proof
is per market, not cross-margin portfolio conformance.

A zero fee scope is unfunded and refuses ordinary and host-exit admissions,
even with a zero quote. Exit reserves apply only to funded scopes. Held fee
migrations may leave unused scopes at zero, but cannot erase committed costs.


## Human inbox

`mtx_core::inbox`, re-exported as `mtx_kit::inbox`, defines bounded messages
and explicit responses. `Message` has a caller-stable `id`, title, body,
severity and a typed kind: notification, alert, task or decision. Decisions
carry distinct choices and an absolute expiry in milliseconds. `validate`
checks bounds before publication. `check_response` rejects incompatible
responses and answers at or after expiry. No response grants execution
rights. Hosts authenticate publishers and respondents, persist messages
before acknowledging them, and bind responses to immutable message IDs.

`Kind::Requirement` is a system-verified prerequisite. `check_response`
rejects every human response to it, including completion and cancellation.
A host resolves it through an independently authenticated evidence path.
This avoids treating a person's acknowledgement as proof of wallet funding.


## Mandate audit outcomes

`Mandate::audit` returns `AuditOutcome::Compliant`, `Violated(Violation)` or
`Unverifiable(EvidenceGap)`. Missing prices, samples, judged takes, inventory
measurements or usable costs are evidence gaps, not proof of a violation.
`failure()` projects both unsuccessful outcomes into `AuditFailure`; live
admission and grading use that projection to remain fail closed. A measured
inventory violation carries a finite `held_usd`, not an optional measurement.

Audit findings serialize with `outcome` and `finding`; the finding's `rule`
names the specific rule or gap. This changes diagnostic output, not the
mandate document schema or its version. Consumers of the former `Breach`
API must match the two failure categories explicitly.


## Scoped operator context

An inventory profile may set `context_path` to an absolute regular JSON file.
`mtxStrategyContext` takes exactly `[]`. The host never forwards this virtual
method to an external RPC. It reads at most 32 KiB and rejects symlinks on Unix.
The envelope contains `strategy`, `wallet`, `sequence`, `observed_ms`,
`expires_ms` and `payload`. The first three must match the running strategy and
current inventory cycle. The lifetime is at most 1000 ms. Future or expired
contexts fail closed. Operators publish by atomic rename.

The returned payload is advisory input. It grants no signing, wallet selection,
fee capacity or mandate exception. The host independently quotes and admits
all resulting orders. Monitoring exposes `inventory_registered_ms` so operator
holding periods survive a restart. Pool session metadata includes
`base_decimals` and `quote_decimals` alongside mint identities.

`cargo run -p mtx-runtime --example inventory_quote -- RPC_URL INVENTORY_VENUE
SETTLEMENT_VENUE buy|sell SOURCE_UNITS_MAX DEPTH_SETTLEMENT_UNITS
ALTERNATE_SOURCE_UNITS` produces read-only quotes for an inventory/bridge and
bridge/settlement route. Zero alternate size skips that quote. The initial
adapter accepts six/nine/six decimal routes, bounds all inputs, batches each
pair of reads and reuses snapshots across sizes. It has no signer or send path.
The caller must check quote age, all-in costs, identities and executable depth.

