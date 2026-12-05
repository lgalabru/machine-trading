# Contracts

## Task authoring checks

`authoring::TaskStep` groups checks by purpose:

- `Definition(DefinitionStep)`: thesis/design, instrument/mandate, teaching guides.
- `Implementation(ImplementationStep)`: family, reference, informed strategy,
  image anchors and practice scenarios.
- `Evaluation(EvaluationStep)`: scoring, probes, ladder, agent trials and execution parity.
- `Publication(PublicationStep)`: agent instructions, README, registry and packaging.

`guide_for(TaskStep)` is exhaustive. The CLI accepts dotted names such as
`mtx task guide implementation.reference-strategy`. CLI help enumerates them.
MCP `task_guide` accepts `{"step":{"phase":"implementation","step":"reference-strategy"}}`.
Status `id` fields use the same phase/step object; gate IDs use dotted names.
Unknown steps and phase/step mismatches are rejected. These replace the old
flat names; `anchor`, `anchors`, `verify` and `deployment` are not aliases.
MCP `next.guide` supplies the tool name and typed arguments; `next` is null
when no unfinished check remains.

`StepState` remains `Done`, `Todo` or `Manual`, serialized in lowercase.
Status is ordered by phase and step. `next` selects the first `Todo`, then the
first `Manual`. Definition coverage, ladder, agent trials and execution parity
remain manual reviews. The old combined verification review is split so each
evidence obligation is visible. Ordering is presentation, not a prerequisite
engine. Deployment evidence belongs to the separate operating lifecycle.

Gate reports retain manual reviews as `not_run`. `GateVerdict` is `passed`,
`failed` or `incomplete`. Any failure wins; otherwise empty reports, unrun checks
and inconclusive checks are incomplete. Warnings are disclosed exceptions.
The CLI exits nonzero on failures so exploratory runs remain useful. A zero
exit status is not publication approval: publication requires `passed` plus
its evidence reviews.

These are authoring checks, not verified task maturity. Manual decisions are
not persisted, and file presence cannot mark them done. Deployment review does
not authorize spending. The future evidence contract is proposed in
[RFD 0013](rfd/0013-task-evidence-lifecycle.md).

## PumpSwap proposal boundary

There is no PumpSwap execution API in this revision. The
[proposed venue profile](../specs/venues/pump.md) uses existing mandate
v0.3.0 references and limits. The
[synthetic example](../specs/examples/pumpswap-bounded-position.json)
tests parsing and auditing; it is not a runtime configuration.
No quote-age, slippage or per-order spending fields are added to the
mandate. The adapter's typed input and output contract must be recorded
here before implementation, following
[RFD 0011](rfd/0011-bounded-pumpswap-execution.md).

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
budget price/limit instructions, with integer upward rounding. Priced compute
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
A packet is at most 1232 bytes. Its TPU wire encoding is retained once; retries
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
It preserves costs, signatures, faults and scope ownership. Scope names and
ledger path cannot change. The caller must update its external launch config to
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

## Deployment setup

A mandate may carry a versioned `setup` policy. Setup is a sub-step of an
installed deployment, not permission to run the strategy. Its funding asset,
integer budget, permitted venues, target inventory and fee reserve are explicit.
The host holds the strategy until fresh finalized inventory satisfies every
requirement. Shadow runs do not acquire assets. Resume cannot bypass setup.
A restart rechecks readiness rather than trusting a persisted ready flag.

Setup plans are separate from the policy. Exact-output acquisitions select the
lowest bounded funding cost among supplied permitted quotes. Unknown outcomes
retain their reservation and prevent another acquisition. Setup cannot enlarge
its authority, borrow, or consume the protected native fee reserve.

`setup` fields in mandate v0.4.0:

| Field | Unit / bound |
| --- | --- |
| `funding_mint` | Caller-supplied mint address |
| `spend_atoms_max` | Cumulative funding-token input ceiling |
| `cost_lamports_max` | Cumulative conservative native cost ceiling, rent and fees |
| `native_reserve_lamports` | Protected native balance, positive |
| `slippage_bps_max` | Integer 0 through 10000 |
| `venues` | At most 32 concrete AMM instrument references |
| `targets` | 1 through 16 unique `{mint, atoms}` positive inventory requirements |

`{"command":"setup","name":"example"}` starts a bounded background attempt.
Its acknowledgement means accepted, not funded. `StrategyStatus.setup.phase`
is `checking`, `funding_required`, `reconciling`, `ready` or `blocked`.
`funding_required` carries token `deficits` and `native_deficit_lamports`;
`reconciling` carries a `signature`; `ready` carries `slot` and `observed_ms`;
`blocked` carries `why`. A ready inventory observation expires after 15 seconds.
Setup uses integer amounts throughout. It does not convert token quantities
through floating-point prices or assert a globally optimal route.

The AMM setup adapter counts standard associated token accounts only. Other
owner accounts remain visible in inventory but do not establish spendability
for an AMM seat. Native SOL is never counted as wrapped-token inventory.

`ChainError::NotSubmitted` guarantees that the current invocation did not call
the transaction transport. It makes no claim about earlier submissions of the
same signature. Setup releases only its fresh reservation on this typed refusal.
An RPC error, timeout or signature mismatch retains the unresolved reservation.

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

## Scoring

There is one scorer, `mtx_grader::scoring`. `ScoringPlan::Headline` requires
informed anchors in every session. `ScoringPlan::Diagnostic(Ceiling)` permits
analysis ceilings. Both use the same formula. A headline cannot carry an
alternate ceiling. `Params::headline()` constructs the benchmark defaults.

`mtx grade --evidence-only` collects unscored execution evidence and refuses
scoring flags or a reward-file destination. Anchor digests and infrastructure
smokes use it; it cannot produce publication scores.

`mtx grade` defaults to `--scoring headline`. Diagnostic runs use
`--scoring diagnostic`. Reports expose `scoring`; `reward` is absent before scoring completes.
Numeric rewards use `score`
and `score_*`. A failed headline writes no grade report or reward. A failed diagnostic may
retain session evidence with `scoring_refused` and no score fields. Old report
formats are refused by rescoring with an explicit migration error. The
scoring-spec hash identifies the formula and parameters; it is not a selector
for an older implementation. See [migration](reference/scoring-migration.md).

## Submission and report states

`SendState::Submitted(signature)` means submission was accepted but execution
has not been observed. Only a successful receipt produces `Landed(signature)`.
A missing receipt retains the submitted signature. The transaction pool tracks
that signature until landing, failure or expiry. Older WASM interfaces receive
`delayed` for submitted transactions because they cannot carry pending signatures or off-chain RFQ responses. RFQ acceptance is
`SendState::Responded(request_id)`, never a fabricated transaction receipt.

`SendRecordState` and `TapeAction` replace report strings. Their existing
lowercase JSON values are preserved. Deserialization rejects unknown values.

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

## Order families

`Action` groups `Book(BookAction)`, `Pool(PoolAction)`,
`Lending(LendingAction)` and `Rfq(RfqAction)`. Each family owns its vocabulary.
For example, `Action::Book(BookAction::CancelAll)` cannot be confused with
closing a lending position. Planning and venue dispatch match these enums.
The existing component wire orders remain flat and are converted at the
boundary; historical WASM interfaces are not rewritten.

## Positions and interaction endpoints

`mandate::MarketRef` replaces `InstrumentRef`. Its `MarketKind` replaces the
ambiguous `Kind`: `OrderBook(InstrumentKind::Spot | Perpetual)`, `Amm` or
`Lending`. Only order books carry a traded product in this model. The parser
and display retain `perp`, `spot`, `amm` and `money-market`, and mandate JSON
retains its `instrument` key. This is a Rust API change, not a mandate-version
change. Staking and LP actions remain unsupported.

`Holding::Lending` replaces `Holding::MoneyMarket`; supplied assets and debt
remain separate in `LendingBalance`. `position()` still returns their net.
`mtx_kit::InterfaceKind` replaces the kit's `MarketKind`. It names the existing
flat strategy-interface profiles, including reserved wire vocabulary, and is
converted exhaustively at the component boundary. Runtime `Venue::markets()`
and `Market::market_ref()` replace their `instruments()` and `instrument()`
accessors. WIT names and payloads stay
unchanged. Neither a market reference nor an interface tag is a holding identity.
See the [concept definitions](../specs/concepts.md).

## Live atomic pool profile

`PoolsSpec.roundtrip: Option<Box<roundtrip::Policy>>` is absent for existing
shadow strategies. Live pools require it plus a setup policy that retains
at least `input_atoms_max` USDC and a positive WSOL target. The two pools
must be distinct, classic SPL WSOL/USDC pools in canonical order.

The policy supplies `input_atoms_max`, `cost_atoms_max`, `profit_atoms_min`
in USDC atoms, `quote_age_ms_max` in 1..=1000, `submissions_max` in 1..=4096,
`duration_ms_max` in 1..=86400000, and at most four `lookup_tables`.
Every admitted route must return at least its encoded input ceiling plus
cost and profit allowances. The second leg must use Raydium CLMM full-input
enforcement. Only atomic grouping is accepted in guest transaction options.
The host rejects extra instructions, incomplete routes, unmatched quotes,
stale or frozen inventory, and unresolved wallet reservations.

Run limits include setup and persist per allocated wallet. The `risk_renew_run`
command renews expired time windows without resetting submission counts, costs
or accounting history.

## Round-trip run renewal

`risk_renew_run { wallet, expected_sequence, duration_ms }` requires a held
risk authority, no pending receipts, unambiguous accounting, an allocated
wallet and an expired admitted run. Duration is positive and at most one day.
The exact journal sequence prevents stale retries. An exhausted submission
count cannot be renewed. A renewal changes only the time window; initial
start time, policy, lifetime submission count, fees and receipt history remain.
The authority remains held until an explicit `risk_hold { held: false }`.

`risk_status.monitoring.roundtrip_runs` reports each wallet's initial start,
current deadline, lifetime submissions, maximum and window phase. An open
window does not imply inventory, mandate or other risk checks will pass.
Older runtimes omit this optional map. Older ledger readers must not be used
after renewal: unknown renewal events fail closed instead of losing authority.

## Coherent pool execution

`ChainClient::account_snapshot(keys)` returns one bank context and accounts
in request order. The RPC implementation bounds the batch to 100 accounts.
Unsupported readers return an error, never an invented context from a second
slot query. `meteora::damm_v2::read_known` requests the pool, two mints, two
vaults and clock in one batch. Missing accounts, a changed identity, and a
clock inconsistent with the batch are errors.

`Snapshot::validate` accepts owner-bearing account views and an observation.
`Snapshot::plan` requires explicit input, minimum output, fee, slippage,
freshness and mint-authority limits. Amounts are integer native token units.
The caller supplies spendable inventory after subtracting reservations.
`Plan::instruction` revalidates a newer coherent snapshot and never lowers
its original output threshold. No plan contains a signer or sends a transaction.

`PoolSeat::swap_instructions` and `swap_to_price` now return `SeatResult`.
Callers propagate unsupported mode and threshold errors instead of panicking.
DAMM v2 supports full exact-input and bounded exact-output swaps. Price-limited
partial fills, DBC and DLMM remain unsupported, never another program's swap.

## Existing-inventory exit decisions

`exit::Policy` supplies an initial integer quantity, a declared quote-token cost
basis, bounded profit targets, loss threshold, trailing threshold and quote age.
It has no default allocation or token identity. `State::reserve` evaluates a fresh
executable liquidation value and records at most one intent. Decisions cannot
increase inventory. `State::settle` advances quantities only for verified successful
receipts; failed receipts consume their declared quote-denominated costs. An
unknown receipt never releases a reservation. The host must persist policy and
state before submission and bind receipts to the reserved transaction and quantity.

This pure exit kernel grants no signing authority and is not automatically
installed by an inventory profile. Live inventory and explicit adoption use the
separate registration and admission contracts below.

## Managed benchmark lifecycle

| Command | Contract |
| --- | --- |
| `just bench ...` | Default for new batches. Save a bounded trial plan before admitting work. |
| `just bench-drain BATCH` | Persist a drain request and return immediately. Active trials continue. |
| `just bench-status BATCH` | Report job states, active names, pending counts and whether each runner still holds its lock. |
| `just bench-resume BATCH` | Require a completed managed shutdown, restore the original seed and proxy endpoint, and run only pending trials. |

The job controller uses `running`, `draining`, `drained`, `complete` and
`failed` states. Its direct CLI exits with code 75 after a successful drain;
the batch recipes treat this as a resumable stop. A job is `drained` only when
no admitted trial remains. Terminal failed attempts remain completed records;
resume never silently retries them.

`.mtx-plan.json` format 1 contains the original Harbor trial configurations.
`.mtx-state.json` contains lifecycle state and counts, and `.mtx-drain` is the
durable admission stop. `.mtx-lock` provides same-worker exclusion. Batch
resume also holds `.mtx-batch-lock` and requires `.mtx-stopped`, which the
launcher writes after all child jobs exit and its proxy is stopped. Controllers
do not persist process environments or proxy secrets. Plan compatibility and complete
trial records are checked before Harbor's resume initialization can remove
anything. The original Harbor configuration and lock checks remain enabled.

## Inventory-cycle transition kernel

`mtx_core::inventory_cycle` describes one bounded inventory cycle. `Policy`
binds the wallet, inventory mint, settlement mint and caller-supplied buy limits.
All quantities use each token's smallest integer units. Policy is immutable
across recovery. It starts flat unless initialized through the explicit
[adoption contract](#explicit-inventory-adoption).

`State::reserved` returns a successor with one pending `Intent`, bound to the
exact signed transaction digest, sequence and last valid block height. A fresh
wallet snapshot supplies available input. A buy requires flat inventory. A sell
cannot exceed the held quantity. Buys consume lifetime attempt and input quotas
at reservation; failure and expiry do not refund them. Buy exhaustion does not
block an inventory exit. A pending intent prevents any further reservation.

`State::settled` accepts exact finalized input/output deltas, a finalized failure,
or independently verified absence after blockhash expiry. RPC timeouts and missing
history are not expiry evidence. Finalized slots strictly increase between distinct
receipts. Repeating the last identical receipt is idempotent, including while the
next intent is pending. Conflicting receipts leave the reservation unresolved.
Partial exits allocate cost basis with integer floor rounding; the final exit
consumes the remainder. Realized settlement-token results exclude native fees.

`checkpoint` and `restore` use a versioned record bounded to 8 KiB. Recovery checks
policy identity and structural invariants. This is not a cryptographic integrity
check: the host must protect the storage directory and independently verify receipts.

`mtx_runtime::live::risk::InventoryCycle` persists successors using the existing
process lock, atomic replacement and file/directory synchronization. An I/O fault
latches the instance closed until recovery. A missing snapshot for an existing lock
cannot create a fresh ledger. Reserving returns only after persistence succeeds.

The standalone store grants no signing authority. Live `PoolsSpec.inventory`
uses the shared authority instead: inventory intent and fees are admitted in
one durable event. Host route verification, wallet-owned deltas, intermediate
residuals, freshness and wallet exclusivity remain mandatory. See
[inventory-cycle admission](#inventory-cycle-admission).

`InventoryCycle::settle_accounting` adapts the shared finalized wallet receipt.
It nets movements across all wallet-owned accounts per mint, validates the exact
input/output direction and rejects nonzero intermediate-token residuals. Failed
transactions must have zero net token movement. Identical receipts are idempotent
through this adapter as well. Account ownership and signature finality remain the
trusted reader's responsibility.


## Inventory-cycle admission

`inventory_cycle::Intent::input_mode` defaults to `Exact` for existing records.
`UpTo` permits a positive actual source spend no greater than `input_units`.
Both modes enforce `output_units_min`. Reservations charge the full maximum;
settlements use verified actual deltas for inventory and cost basis.

`Authority::register_inventory_cycle` permanently binds a configured wallet to
one configured strategy and policy. `stage_inventory_plan` accepts a host-verified
plan, not a guest instruction stream. Registration alone cannot send. Every send
must match the staged compiled message and pass shared inventory and fee checks.
An ordinary send through a registered wallet is rejected. Inventory, signature
provenance and fee reservations share one durable event; finalized settlement
updates both ledgers in one event.

`ChainClient::latest_blockhash_context` returns a blockhash and optional
last-valid block height. Its default reports no height. The RPC implementation
reads both from one response. Inventory admission requires a known height for
the exact transaction blockhash; other strategies retain their existing behavior.

### Inventory live profile

`PoolsSpec.inventory` selects `InventoryProfile`, with a cycle policy, bridge
mint and at most four lookup tables. Live hosting requires exactly one of
`roundtrip` or `inventory`. The current adapter requires USDC settlement,
WSOL bridge, a Meteora inventory pool and a Raydium settlement pool.
The profile wallet must equal the runtime signer. A finite positive mandate
drawdown limit and funded setup are mandatory. Inventory wallets are exclusive
across live strategies even after setup. A preexisting balance is not implicitly adopted:
admission refuses a finalized balance different from the tracked position.

`setup::Target.atoms = 0` requires an initialized, unfrozen associated token
account. It grants no token acquisition authority. Missing accounts remain
setup deficits and consume only the explicitly bounded native setup budget.
The installer supports extension-free SPL and Token-2022 mints. Account-only
reservations persist zero token input and output, with positive native cost.
An inventory profile requires this zero-quantity target for its inventory mint.

### Explicit inventory adoption

`InventoryProfile.opening` optionally declares an `OpeningPosition`: quantity,
settlement-denominated basis, `BasisKind`, finalized evidence slot and evidence
digest. `AcquisitionCost` means a documented purchase cost; `AdoptionValue` means
a documented value at adoption. Neither is inferred from a deposit.

`State::adopted` initializes that exposure without a synthetic trade or consuming
new-buy budgets. `Authority::register_inventory_position` checks fresh finalized
custody quantity and slot before persisting the opening. Re-registration must
match its original provenance exactly. Setup activation registers the cycle
before lifting its hold. `FeeRiskMonitoring.inventory_cycles` exposes durable
position views keyed by strategy, including pending intent and last receipt.


`mtxInventoryPosition` is a local, scoped guest read with exactly `[]` parameters.
Only a live inventory guest receives this adapter. It exposes its own position,
registration time, current time and fresh available settlement balance. It never
forwards this method to a chain RPC or accepts a caller-selected wallet. Missing
funding evidence returns a null balance and an explicit error, never zero.
The status encodes cumulative signed realized amounts as decimal strings to
preserve values outside JSON integer precision. Adoption registration time is
durable and cannot reset a holding deadline when the process restarts.

## Artifact recovery verifier

`recovery_verifier:RecoveryVerifier` requires `grader_path`, `grader_sha256`,
`grader_revision`, `workers` and `execution_timeout_sec`. It accepts 1–16 workers
and an execution budget between the published task budget and 24 hours. The
caller must allocate exactly that many container CPUs and at least 2 GiB per
worker plus 4 GiB overhead. The adapter refuses agent environments and scripts
without exactly one `--jobs 4` and one `--anchor-jobs 4`. Only those two values
change. Recovery does not change the draw, session count, strategy or scoring.


### Grading recovery controls

- `CachedVerifier.execution_timeout_sec`: explicit inner execution budget,
  at least the task budget and at most 24 hours. `memory_mb` accepts 12–256 GiB;
  resizing never lowers an existing allocation.
- `RecoveryVerifier.anchors_directory`: optional validated private anchor cache.
  The grader independently rejects mismatched executable, snapshot, draw, seed,
  rules or anchor components. Reuse restores complete anchor trajectory evidence.
- `verifier/grading-state.json`: independent `running`, `complete`, `timed_out`,
  `interrupted` or `failed` state, execution budget, timestamp and exception type.
  An earlier agent error cannot overwrite this record.
- Managed jobs reject contradictory verifier deadlines before starting a trial.
  The outer deadline covers execution, the configured queue wait, and 600 seconds
  cleanup. Cached verifiers default to a 600-second queue limit, at most one hour.

### Private session checkpoints

- `MTX_SESSION_CHECKPOINT_DIR`: private persistent directory, mode `0700`.
  Contains sensitive verifier state and must never be mounted in an agent or
  uploaded with benchmark results. Only isolated component sessions are resumed.
  The caller retains the same directory across process restarts. Changed inputs
  select a different identity; corrupt completed records are an error.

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

## Wallet funding preflight

`mtx wallet check` reads funding without a keypair or a control socket.
It never signs, sends, creates accounts, wraps SOL or enables a strategy.

```sh
mtx wallet check --rpc-url http://127.0.0.1:8899 --owner <public-key> \
  --native-reserve-lamports <fee-and-tip-reserve> \
  --token <mint>:<required-atoms> --token <destination-mint>:0
```

Requirements are explicit integers. There is no default allocation or
estimated profit. Up to 24 distinct classic SPL Token mints are accepted.
Token-2022 is refused until extension sizes and semantics are supported.

The kit API is `mtx_kit::chain::funding::inspect`, available with just the
`chain` feature and no strategy runner. It fetches the owner,
mints and exact ATAs in one confirmed account snapshot. RPC data slices
are limited to 166 bytes per account. The snapshot records its slot.
Two rent quotes cover the system account and classic token accounts.
The whole operation times out after ten seconds. No owner scans occur.

The native requirement is the rent-exempt system-account floor plus the
requested operating reserve and rent for missing ATAs. Each token has its
own available amount, required amount and shortfall. An existing frozen,
uninitialized or incorrectly owned account is refused, not counted as
spendable. Mint, owner and account layout are checked. WSOL additionally
checks its native reserve and lamport backing; unsynchronized lamports
are reported separately and do not count as spendable tokens.

The JSON report records `slot`, `owner`, `funding` and `tokens`.
`funding` is `sufficient` only when every requested balance is covered.
`native` includes `available_lamports`, `reserve_lamports`,
`account_rent_lamports`, `creation_rent_lamports`, `required_lamports` and
`shortfall_lamports`. Token rows include `mint`, `account`, `decimals`,
`exists`, `available_atoms`, `required_atoms`, `shortfall_atoms` and
`unsynced_native_lamports`. All arithmetic is checked. Overflow is an error.

Exit status is 0 for sufficient funding, 2 for a funding shortfall, and a
nonzero error for invalid input or unavailable evidence. A shortfall still
prints the full JSON report. Funding sufficiency is not live readiness,
transaction simulation, a fee quote for an exact plan, or confirmation.
Balances can change after the snapshot. The pool shadow guard remains.

### Funding validation

`just kit-chain-check` checks the minimal chain feature and the chain unit
tests. The default and all-feature builds also check the preflight. The
native strategy-session RPC import requires its runner; direct funding
reads use `RpcChainClient` independently of that process transport.

### Explicit nonlanding recovery

Control command `risk_reconcile_expired` takes `signature`, `end_slot`, and
`expected_sequence`. The authority must be held. The configured history endpoint
supplies finalized signature-only blocks; callers cannot supply their own proof.
Any gap, inconsistent ancestry, observed signature, insufficient age, unsupported
reservation or concurrent sequence change returns an error without releasing the
reservation. The operation has a 180-second deadline. Clients should allow a
slightly longer response timeout and inspect `risk_status` after disconnects.
Repeated recovery of an already resolved record is refused without mutation.

The CLI equivalent is `mtx live risk-reconcile-expired --signature <signature>
--end-slot <slot> --expected-sequence <sequence>`. This does not renew run windows,
raise limits, or authorize trading. Retained `expiry_proof` records distinguish
proven nonlanding from a confirmed zero-fee receipt.

## Durable execution observations

`Command::Executions { after_revision, limit }` reads the risk authority's
retained execution snapshots. `limit` is 1 through 64. The reply contains
`records`, `next_revision`, `latest_revision`, and `gap`. Consumers persist
records and their cursor atomically. Snapshots may skip intermediate states;
this is a recovery feed, not an exhaustive transport-attempt audit log.

A reservation is `admitted`. Transport acceptance is `submitted`, never proof
of landing. An uncertain transport result is `unconfirmed`. Finalized receipts
produce `finalized` or `finalized_failed`, with slot, network fee and bounded
error text. `expired` requires the existing finalized nonlanding proof.
`settled_unclassified` preserves older fee-only evidence without inventing
success. Missing historical timestamps stay absent.

The authority retains 8192 snapshots and never evicts an unresolved snapshot.
`gap` reports eviction past the consumer cursor or a cursor beyond the ledger.
Consumers continue from `next_revision` and disclose incomplete older history.
Asset deltas use signed decimal strings in integer token units. Native deltas
include network fees. They are not a valuation or realized profit calculation.
At most eight asset flows are returned; `flows_complete` declares truncation.

## Prediction replay evidence

`mtx_core::prediction::Replay` is the venue-independent, read-only debugging
contract. Schema `mtx-prediction-replay-1` describes one binary contract,
its issuer, a listing venue, explicit YES/NO spot references, a mandate and
at most 4096 account observations. It is not a live execution capability.
Outcome references use the mint as their symbol. A router never replaces
the issuer or listing identity. All balances use the contract's common
collateral/outcome decimal scale. Adapters with different token scales must
normalize exactly or refuse export.

Frames carry slots, actions, phase, optional quote probability in millionths,
quote slot and integer balances. Readers reject unknown fields, invalid
transitions, nonconserved collateral and values outside exact JSON bounds.
The initial frame is an observation. Subsequent frames record one action each.
The schema covers binary winner-takes-collateral settlement, not void refunds.

The mandate audit covers recorded position ranges and fill sides. Policies
requiring worst-level prices, valuation, transaction costs, deployment or
reduce-only evidence are refused. A compliant result is scoped to the
supplied observations; it neither authenticates the artifact nor grants
permission to send transactions. CLI and Studio readers cap files at 4 MiB.

## Authored prediction scenarios

`mtx-prediction-scenario-1` is an executable offline plan, distinct from
recorded evidence. It selects a supported venue adapter, a synthetic
resolution, a mandate and 1–24 quote or trade steps with YES quote probabilities,
input amounts and minimum outputs. Observe steps require zero amount and
minimum output. The Forecast adapter only operates on
its pinned historical fixture and synthetic accounts. The description is
an experiment label, never a replacement for the issuer's contract rules.

Before sending each trade, the local runner simulates it with the six
account observations required by the replay schema and submits that
candidate trace to MTX's shared mandate auditor. Failure prevents send.
After confirmation it reads and audits actual balances. This is local
fixture admission, not a live Jupiter router or production authority.

Execution freezes its validated input beside the result. Completed evidence
is published atomically without replacing an existing artifact. Studio never
uses a partial result as a finished replay. The local runner permits one
active experiment per process and bounds execution to 30 minutes, with a
256 KiB diagnostic ceiling.

## Market preparation observations

`mtx_core::preparation` contains pure, bounded background analytics. A caller
provides a market identity, `Requirements`, and finalized `Observation` values
with contiguous coverage. `Series::push` rejects invalid or out-of-order input
without mutation. A forward gap resets the window. A zero-volume interval is
valid only when the adapter has independently verified coverage.

`Requirements` declares interval, window length, minimum active intervals and
maximum age. At most 10,081 observations are retained. `backfill_start_ms`
computes a bounded requested starting time, not a certificate of availability.
`Profile` separates warming, inactive, stale and ready data. Ready data is not
permission to place orders. Extrema describe closes, not intrabar prices.
Strict three-close turning points carry both event and confirmation timestamps.
The latter is the earliest time a consumer may use the point.

Checkpoints are versioned, bound to market and requirements, and limited to
2 MiB. Restore validates every observation and rejects gaps rather than silently
truncating persisted history. Reports use interval log-return volatility and
close-to-close drawdown; they do not estimate intrabar liquidation risk.

`preparation::stress::simulate` resamples consecutive return blocks using a
caller-supplied seed, cost and terminal shock. It admits at most 1,024 paths of
256 intervals. Report quantiles describe these simulated marked-price paths,
not strategy fills or calibrated forecasts. Loss of liquidity explicitly means
no executable exit. It must not be interpreted as a fill at the last mark.
