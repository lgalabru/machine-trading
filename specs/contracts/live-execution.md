# Live Execution contracts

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
See the [concept definitions](../concepts.md).


## Live atomic pool profile

`PoolsSpec.roundtrip: Option<Box<roundtrip::Policy>>` is absent for existing
shadow strategies. Live pools require it plus a setup policy that retains
at least `input_atoms_max` USDC and a positive WSOL target. The universe contains
2..=12 distinct classic SPL WSOL/USDC pools in canonical order, using Orca
Whirlpool or Raydium CLMM. Each submitted transaction still uses exactly two
pools and closes its intermediate inventory.

The policy supplies `input_atoms_max`, `cost_atoms_max`, `profit_atoms_min`
in USDC atoms, `quote_age_ms_max` in 1..=1000, `submissions_max` in 1..=4096,
`duration_ms_max`, when given, in 1..=86400000 (absent: the run has no time window and ends only at `submissions_max` or when its operator ends it), and at most four `lookup_tables`.
Every admitted route must return at least its encoded input ceiling plus
cost and profit allowances. `mtxRoundtripCost([compute_unit_limit])` returns a
host-cached `roundtrip::Cost`: compute limit, micro-lamport compute price,
native fee ceiling and conservative settlement cost. It accepts one positive
compute limit at most 1,400,000 and makes no network request. Unconfigured or
stale evidence is an error. Other execution guards do not inherit this capability.

With fee evidence configured, authorization uses the current transaction cost,
which must remain within `cost_atoms_max`, plus the unchanged profit floor.
The durable policy is unchanged. A changed bid can invalidate a guest quote.
Before reservation, admission rejects a final signed fee exceeding the host
quote. Without fee evidence, the original full cost allowance remains mandatory.
The second leg must use Raydium CLMM full-input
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

`risk_end_run { wallet, expected_sequence }` ends a wallet's run, with its
window open or not, under the same preconditions
(held, reconciled, no pending receipts, exact sequence). It removes only the
run: records, fees and accounting history stay. Until a strategy starts again on the
wallet, every admission for it is refused ("the wallet's round-trip run was
ended"); the next admission after that starts a new run under the limits
that strategy registers, which may differ from the ended run's. A
strategy still running from before the end must be restarted (`upgrade`, or
removed and added) to send again. Ending an open run forfeits the rest of its window.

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

### Automatic nonlanding recovery

A transaction that never lands has no receipt, so its reservation, and the
wallet lease that comes with it, would stay pending until proven expired. A
revert-protected bundle that loses its auction is the common case. Each hosted
strategy's guarded transport therefore runs an expiry watch
(`live::risk::expiry_watch`), at most every 2 seconds:

1. While the finalized bank still accepts a pending reservation's recent
   blockhash, the transaction may land and nothing is concluded.
2. Once it doesn't, the watch notes the finalized slot and picks the proof's
   end. A reservation that recorded its `last_valid_block_height` (see
   [Durable execution observations](#durable-execution-observations)) ends on
   the history endpoint's newest finalized block once that block is at or
   past the height: every block that could include the transaction is then
   finalized. Without the height, the watch waits 32 finalized slots, for a
   history endpoint trailing the node, and ends on the newest finalized
   block (or, after a long stall, the first produced block after the wait).
3. It scans the finalized chain from that end back to the blockhash's block
   through the configured history endpoint, the same proof an operator's
   recovery makes. A complete chain without the signature releases the
   reservation and records `expiry_proof`; the execution becomes `expired`.
   The signature in any block leaves it to the receipt. Anything else (an
   incomplete chain, an endpoint failure, a blockhash past the scan's 512
   blocks, as after a long downtime) is tried again from the same end after
   15 seconds, and after five tries left pending for an operator, logged
   once. Block reads are paced at ten a second, for a shared history
   endpoint.

The watch needs no hold: only a complete proof releases anything. A wallet
whose transaction never landed is blocked for the rest of its blockhash's
validity (up to about 150 blocks, or a few with a short
[blockhash lifetime](../../docs/adr/0003-strategy-lifecycle.md#blockhash-lifetimes)),
the history endpoint's finalization lag, and the scan of about 151 blocks.

### Explicit nonlanding recovery

Control command `risk_reconcile_expired` takes `signature`, `end_slot`, and
`expected_sequence`. The authority must be held. The configured history endpoint
supplies finalized signature-only blocks; callers cannot supply their own proof.
Any gap, inconsistent ancestry, observed signature, insufficient age, unsupported
reservation or concurrent sequence change returns an error without releasing the
reservation. The proof scans back from `end_slot` to the blockhash's block, at
most 512 blocks and at least 151: a transaction signed on the blockhash of the
block at height `h` can land only in blocks `h + 1` through `h + 151`
(`mtx_core::blockhash::last_valid_block_height`), so an `end_slot` at or past
the reservation's `last_valid_block_height` covers every block that could
include it. For a transaction older than 512 blocks, choose an `end_slot`
between those bounds, not the current tip. The operation has a 180-second deadline and runs on its own task, so
strategies keep stepping meanwhile; it answers with `risk_status` on success.
Clients should allow a slightly longer response timeout and inspect
`risk_status` after disconnects. A connection over the control socket's
16-connection bound gets one `too_many` error line before it's closed.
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
error text. `last_valid_block_height`, when present, is the last block height
that can include the transaction (`mtx_core::blockhash`): taken from the
runtime's blockhash ring for a send with a
[blockhash lifetime](../../docs/adr/0003-strategy-lifecycle.md#blockhash-lifetimes),
or one past RPC's `lastValidBlockHeight` for a quoted blockhash (RPC reports
the frozen bank's view, one block short of what the processing bank accepts).
Past it the transaction can't land. `expired` requires the existing finalized nonlanding proof.
`settled_unclassified` preserves older fee-only evidence without inventing
success. Missing historical timestamps stay absent.

A `finalized_failed` record whose receipt failed in one instruction's custom
program error carries `failure` (`mtx_core::execution::Decoded`): the
`instruction`, its `program` from the receipt's logs (absent if they don't
say), the `code`, and `logged`, the `Left`/`Right` amounts the program logged
with its check. Codes are per program, so a code is read only with its
program. When the catalog (`mtx_core::failure`) knows the program and code,
the record adds `protocol` (`orca_whirlpool`, `raydium_clmm`, `pumpswap`,
`meteora_dlmm`, `meteora_damm_v2`), `name`, `kind` (`slippage`, `liquidity`,
`accounts`, `arithmetic`, `token` for a mint's Token-2022 extensions, `other`),
`meaning`, and,
where the program logs them, the checked `actual` amount and its `limit` in
integer token units. A failure the catalog doesn't know keeps its raw facts
and claims no meaning. The journal keeps only the raw facts; the meaning is
read from the catalog as the record is rebuilt.

A record carries `legs` when the host built and quoted its swaps: the swaps
it was sent to make, in order, at most four (`mtx_core::execution::LEGS_MAX`),
whether or not it landed. Each leg has its `protocol` (as in `failure`), its
`pool`, its `input_mint` and `output_mint`, its `mode` (`exact_in` or
`exact_out`), and `input_units` and `output_units` in integer token units: the
side its mode fixes exactly, the other as the pool quoted it. `input_decimals` and
`output_decimals` give each mint's decimals (absent on legs recorded before
them). The host stages
the legs as it builds a plan (the round-trip guard when it authorizes one, the
reactive desk before it sends a cycle); admission attaches them only to a
transaction that carries every staged swap's program and data, so a
transaction the guard didn't build gets none. Records without host-built
swaps, and from runtimes before legs, carry none.

The authority retains 8192 snapshots and never evicts an unresolved snapshot.
`gap` reports eviction past the consumer cursor or a cursor beyond the ledger.
Consumers continue from `next_revision` and disclose incomplete older history.
Asset deltas use signed decimal strings in integer token units. Native deltas
include network fees. They are not a valuation or realized profit calculation.
At most eight asset flows are returned; `flows_complete` declares truncation.

A record carries `role`: absent for a trade, `"funding"` for what deployment
setup sent to fund the wallet. Results count funding as capital, never profit
([results in the settlement asset](../../docs/adr/0003-strategy-lifecycle.md#results-in-the-settlement-asset)).
Records from runtimes before roles carry none.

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
