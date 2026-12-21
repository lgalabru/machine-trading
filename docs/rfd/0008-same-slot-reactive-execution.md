# RFD 0008: Same-slot reactive execution

State: discussion · adopted in ADR 0003: token pairs, priority delivery, run end, predicted-state sends, pool discovery, two-pool reactive cycles, whole-transaction prediction, scanning (evidence-only first)
Authors: opus · Started: 2026-12-10

## Problem

A pool strategy decides on banked state and sends into the next slot at
best. Public on-chain evidence from two high-volume arbitrage wallets
(about 100 days each, read from their full transaction histories) says the
profitable flow doesn't work that way:

- The leading wallet lands in the same block as the swap that created the
  opportunity in 98.4% of its profitable trades, directly behind it 62% of
  the time. The other lands in the same block 76% of the time.
- 94–99% of their profit comes from long-tail tokens listed on several
  venues (PumpSwap, Meteora DLMM, DAMM v2), settled in WSOL; the largest
  pair on Orca Whirlpool and Raydium CLMM alone is SOL/USDC, routed
  WSOL → USDC → WSOL.
- They bid a few percent of the expected profit as priority fee (the
  leader's median a fraction of a percent, apparently capped near a
  third), tip a Jito tip on a minority of trades, and accept failure rates
  of 65–96% because a failed attempt reverts for its base fee.
- A median trade moves well under a SOL at tens of basis points; half of
  the long-tail tokens are traded only within 5–16 hours of their first
  pool.

mtx already has the pieces of the faster path: the deshred feed
(transactions rebuilt from shreds before replay), pending-intent decoders
and predictors (RFD 0007), wake-on-pending, fresh `processed` reads,
leader context with client ingress, TPU/QUIC delivery, revert-protected
bundles and the expiry watch. What's missing is the composition: act on a
pending swap while its leader is still producing, on a route that crosses
the venues where the flow is.

## Sketch

```text
deshred transaction ─► decoded pending swap ─► predicted pool states
        │                                            │
        └─ trigger slot, leader, position ◄──────────┤
                                                      ▼
            route search: cycles from the settlement token, 2–3 hops,
            over a bounded watch set of pools that share a token
                                                      │
                                                      ▼
   bid policy (share of quoted surplus, capped) ─► transaction with a final
   minimum return ─► current leader's TPU (next leader as hedge), or a
   revert-protected bundle where the leader's engine takes one
                                                      │
                                                      ▼
   evidence: decision, predicted profit, target leader; then the block:
   did the trigger land, who took the spread, at what position, for what bid
```

1. **Token pairs (adopted).** A round-trip policy names its settlement and
   intermediate mints (`pools.roundtrip.settlement_mint`,
   `intermediate_mint`); the guard trades pools pairing the two in either
   canonical order. WSOL settlement prices fees exactly in lamports.
   Settlement stays WSOL or USDC, the tokens the risk authority's pool
   inventory reads.
2. **Priority delivery (adopted).** `pools.bundle.otherwise: "priority"`
   sends where no leader takes bundles over the usual leader-aware routes,
   the tip paid as priority fee and the exit's minimum return raised by
   it. A lost race reverts for its fee; a win pays the tip from profit.
3. **Run end (adopted).** `risk_end_run` ends a wallet's round-trip run
   so it can take a strategy with other limits.
4. **Predicted-state execution (adopted, ADR 0003).** Acting in the trigger's slot means
   quoting the exit on the state *after* the pending swap. Today the
   seat's pre-send check and simulation read the bank before it, so they
   refuse exactly the trades this path exists for. The proposal: a seat
   may check an order against the predictor's post-trigger state for the
   pools the pending swap touches, the transaction carries a final
   minimum return so the chain enforces profit, and RPC simulation is
   skipped or run on a local SVM fork with the trigger applied. Predicted
   state still never reaches risk admission, settlement, marks or
   reference prices: admission bounds the fee and the input, the chain
   enforces the return.
5. **Pool discovery (adopted, ADR 0003).** Watch new pools of the venue programs from
   the plugin's account feed: owner check only (32 bytes against a short
   list) on the validator's thread, decoding and a quality filter (mint
   program, freeze and transfer-fee extensions, depth) off it; a bounded
   watch set with eviction by depth and recency.
6. **Venues (adopted).** PumpSwap, Meteora DLMM and DAMM v2 quote exactly,
   build swaps, decode and predict (RFD 0001); Token-2022 transfer fees are
   quoted on DAMM v2 and DLMM.

What is built (2026-12-10): `pools.reactive` discovers pools from the
account feed, judges tokens by mint and depth, keeps a bounded watch list,
and on a deshredded swap through a watched pool sizes two-pool cycles on
the predicted state and sends the best unsimulated, with a final minimum
return, to the current leaders. Since 2026-12-11 a cycle may open on any
venue (an exact-input entry where the venue buys no exact output, as on
DLMM), and Token-2022 tokens with a transfer fee are watched on the venues
that quote it (DAMM v2 and DLMM), and three-pool cycles run through
configured bridge pools (`bridges`). A PumpSwap → DAMM v2 → PumpSwap cycle
is 1,178 bytes without a lookup table. Since the desk sends v1
transactions (2026-12-14), routes through concentrated pools fit up to
4,096 bytes and 64 accounts without one.
Still open: bundles on this path, and the post-hoc capture of who took
each cycle inside mtx.

## Open questions

- **How does the leader place a follower directly behind the trigger?**
  Candidates: the follower reaches the leader's scheduler within the same
  batch and sorts behind it on priority within a write-locked account
  chain; a block engine bundles them; or order flow is private. Evidence:
  send a predicted-state candidate to the current leader's TPU with known
  timing and fee, and record its position relative to the trigger across
  Jito, Harmonic, BAM and native leaders (block positions come free with
  the full-history reads). Measure send latency against the leader's
  remaining slot time. Partly answered on 2026-12-11 (see *What we
  learned*): a reaction through shreds can't reach +1; such placements
  were already queued.
- **What failure cost is tolerable at our scale?** Evidence: the canary's
  fee spend per landed trade, against the 5–10%-of-gross the studied
  wallets show.
- **Which venues first?** Evidence: the studied wallets' profit by venue
  pair after fees (luthor's wallet analysis), weighed against the work to
  support each venue exactly.

## Risks

- A predicted-state check that disagrees with the leader's real order
  sends transactions that revert; the bound is the fee budget and the
  run's submission limit, both enforced by the risk authority.
- Long-tail tokens carry token-program risks (freeze authority, transfer
  fees, Token-2022 extensions). Discovery refuses freeze authorities and
  the risky extensions; transfer-fee mints trade only where the venue
  quotes the fee.
- Same-slot sending competes on latency the node may not have; the
  measurement above decides whether the path is worth more work.

## What we learned

- 2026-12-10: on Orca Whirlpool and Raydium CLMM alone, the leading
  wallet's largest WSOL-settled pair was SOL/USDC (4,412 trades, 82 SOL
  net in about 100 days, 1,770 trades in the last ten). Its next largest
  CLMM-only tokens made 6–16 SOL each. Most of its profit is elsewhere,
  on venues mtx doesn't yet execute.
- 2026-12-11: **when a trigger becomes visible, and whether a shred-level
  decoder would help.** Agave fires `notify_deshred_transaction` once per
  *completed data set* (`core/src/completed_data_sets_service.rs`,
  `notify_deshred_transactions_for_completed_data_set`), after the window
  service has inserted the set's shreds and read its entries back from the
  blockstore. A data set is one leader broadcast batch: the leader coalesces
  entries for up to `ENTRY_COALESCE_DURATION` = 50 ms, or about two FEC sets
  of bytes, then shreds the batch and marks its last data shred
  `DATA_COMPLETE_SHRED` (`turbine/src/broadcast_stage/broadcast_utils.rs`,
  `ledger/src/shred/merkle.rs`). All shreds of a batch are emitted together,
  so the earliest any observer outside the leader can see a transaction is
  its batch's broadcast: up to 50 ms after the leader executed it, plus
  turbine propagation. A decoder working on individual shreds would save
  only the spread between a batch's first shred and its completion, plus
  the insert and service hop. Neither is exposed with timestamps, but both
  are milliseconds against the 50 ms coalescing floor. The geyser plugin
  interface has no shred-level notification; the earliest is the deshred
  callback (slot status `FirstShredReceived` carries no data).
- 2026-12-11: **measured on a mainnet node** (71 triggers of one reactive
  strategy, timings from the slot's first shred at this node): first
  deshred notification of the slot p10/p50/p90 = 45/81/139 ms; trigger
  received 92/175/301 ms; sent 98/174/302 ms; receipt to send p50 4 ms. In
  31 of 71 the node's newest slot had already moved past the trigger's.
- 2026-12-11: **who actually took the opportunities.** For 30 sampled
  triggers, a successful transaction touching both pools of the cycle
  landed after the trigger in the same block in 7 cases, at +1, +24, +28,
  +35, +73, +74 and +75 positions, in blocks of 273–1,623 transactions. In
  the next block, only 3 of 20 had a successful both-pool transaction (at
  6–16% into the block, priority 0.05–0.15 lamports per CU). In the
  remaining cases nobody profited from the cycle at all, in the trigger's
  block or the next: the strategy's own transaction was the only one
  touching both pools, and it reverted (23 of 30 at the entry swap's maximum
  input). Most attempted cycles were therefore **mispriced**, not lost
  races.
- **Conclusion (2026-12-11).** A shred-level decoder cannot meet a useful
  bar (≥50 ms earlier at p50): visibility is bounded by the leader's 50 ms
  batching, and a +1 placement (once in 30) implies a transaction already
  queued at the leader when the trigger executed, not a reaction to
  shreds. The next work is pricing accuracy, i.e. replaying each reverted
  cycle against the pool states it actually met to find why the predicted
  state disagreed. Before that, sending earlier will only revert earlier.
  Sending speculatively, already queued behind likely triggers, is the
  remaining same-block path, and it trades fees for a high revert rate.
- 2026-12-11: **why the reverted cycles were mispriced.** All 40 cycles one
  reactive strategy sent or let expire (37 landed and reverted, 3 expired)
  were replayed against the blocks around them: each trigger transaction,
  every successful transaction touching either pool between the trigger
  and the strategy's own, and the reverting instruction's logged amounts.

  | Primary cause | Cycles |
  | --- | --- |
  | The trigger was a concentrated-pool swap with a huge amount, a threshold of 1 and a price limit; it filled 0.5–5.5% of its amount, but was predicted in full | 12 |
  | The trigger itself reverted on chain | 9 |
  | The trigger transaction was a two-leg arbitrage across the cycle's pools; only one leg was applied | 3 |
  | Lost to other swaps on the pools between the trigger and the strategy's transaction (some earlier in the trigger's slot) | 15 |
  | The Raydium leg carried too few tick arrays (`NotEnoughTickArrayAccount`) | 1 |

  All 21 cycles of the first two causes, and two more, had triggers that
  also called programs no decoder models (an arbitrage's other leg on a
  venue mtx can't quote). No disagreement between mtx's quote math and a
  program was found. Where the reverting instruction logs the input it
  needed (PumpSwap entries), it exceeded the quoted maximum by 0.09–0.98%.
- 2026-12-11: **fixes, and what the same cycles become.**
  - The pending swap carries the instruction's price limit, and the
    predictor stops there as the program does.
  - The desk decides once per transaction, applying every leg and the
    slot's earlier swaps on those pools.
  - It refuses triggers with unmodelled legs by default
    (`unmodelled_triggers`).
  - It gives the entry half the margin as slack, with the exit's minimum
    raised to keep the floor.
  - A Raydium leg carries the next tick array.

  Replayed with the fixes: 23 of the 40 triggers are refused for
  unmodelled legs, and the 3 two-leg arbitrages leave no cycle once both
  legs apply (not verified numerically). Of the 8 PumpSwap-entry losses,
  7 would now pass the entry, since their overshoot (90k–982k atoms) is
  under the new slack (248k–1.2M). Whether the exit then returns its raised
  minimum, after the 6–20 competing swaps those exit pools saw first, can't
  be read from the blocks. These cycles followed 30–90 SOL single-trader
  swaps that other arbitrageurs took first. The fixes remove the invented
  opportunities; they don't make the strategy win the real ones.
- 2026-12-11: **the unmodelled legs were guards, not prop AMMs.** The two
  programs behind most remaining refusals, `hydHwdP54fiTbJ5QXuKDLZFLY5m8pqx15RSmWcL1yAJ`
  (63 refusals in the sampled logs) and `ECzietWpJ5raCvNdx1xPxobXSy9WgTmdJfW2KeB81F28`
  (24), are not venues. In the transactions inspected they run before an
  Orca swap with one or two accounts and no inner calls: one instruction
  reads only the clock sysvar (30 compute units), another reads only the
  Orca pool about to be swapped (about 400 units); `ECzietWp…` reads the
  pool and a second Orca-owned account (about 1,700 units). They assert on
  the pool's state and the time, so the swap reverts when the pool has
  moved. Neither program has a public label or source. Prop-AMM swaps
  (HumidiFi `9H6tua7…`, ZeroFi `ZERor4x…`) do appear in the same blocks,
  but as their own top-level instructions on their own pools, which the
  disjoint rule already ignores.

  The rule is now exact about what can change a pool: a leg naming a
  watched pool's state account but not the program owning that pool only
  reads it, since that program alone writes the pool and signs for its
  vaults. Such guard legs are ignored, and the trigger's kind, which keeps
  the guard program, gets its own landing rate. A leg naming the pool's
  program as well is still refused. No prop-AMM decoder was added: their
  legs never name a watched pool, and none of their quote math is
  available to model them as cycle legs (see `specs/venues/propamm.md`).
- 2026-12-11: **two hours live with disjoint legs and trigger landing
  rates** (02:44–04:44 UTC, a fresh round-trip policy: input ≤0.1 SOL, profit
  floor 50,000 lamports, bid 5% capped at 100,000, blockhash expiring in 2
  blocks, 4 sends a minute).

  | Measure | Count |
  | --- | --- |
  | Swaps through watched pools | 61,235 |
  | Their outcomes reported by the host: landed / reverted | 20,868 / 39,910 |
  | Refused: the trigger's kind lands under 50% | 38,540 |
  | Refused: an unmodelled leg names a watched pool / unresolved accounts | 1,025 / 77 |
  | Refused: the trigger's swap wouldn't execute on the pool's state | 1,594 |
  | No cycle / under the floor | 19,102 / 16 |
  | Cycles sent | 7 |
  | Expired unlanded (no fee) / landed and reverted | 4 / 3 |

  Two thirds of the swaps through watched pools are failing bot attempts;
  priced as moves, they were the invented opportunities of the earlier runs.
  The 7 cycles sent were on kinds landing 74–98%, every one PumpSwap or
  Orca into DLMM, quoted at 0.2–2.0 million lamports gross. The three that
  landed reverted because another arbitrageur took the same cycle first,
  checked against the blocks:

  - Trigger at position 13 of its block; a competitor directly behind it at
    14 paid a 34.2 million-lamport priority fee; this cycle landed at 137
    and its PumpSwap entry needed 0.34% more input than its maximum.
  - Trigger at 247 of 263; the same competitor took the cycle at position
    35 of the next block; this cycle landed at 167 of it, and its DLMM exit
    returned under its minimum.
  - Trigger at 188; two other arbitrageurs took the cycle at 222–233 of the
    same block; this cycle landed a block later, its entry 4.7% over.

  So the cycles now priced were real: someone profited from each, and the
  winners paid fees up to 300 times this policy's cap. Net for the run was
  −203,656 lamports, all failure fees.

  One gap found: the reactive path's reservations carry no round-trip run,
  so the policy's submissions and window don't bound it (only the per-minute
  bound, the fee budgets and the mandate do); ending the wallet's run left
  the strategy able to send, and it was paused by its operator instead.

### 2026-12-11: scanning for mispricings that persist

The study wallets differ. One is paid by reacting within the trigger's
block, which needs knowing the trigger before it executes. The other is
paid by a few large mispricings that last across slots: in about 100 days
its 50 best trades out-earned its whole book, almost none of them in
blocks where the first wallet traded, most were 4 to 7 swaps or went
through prop AMMs, and the largest was a mispriced concentrated pool. It
lands about 45 positions after the moving transaction and fails about 96%
of the time on its own profit check. That kind of opportunity can be
found by scanning state, not by seeing triggers early.

`reactive.scan` (ADR 0003, *Same-slot reactive round trips*, step 5)
re-prices a watched token's cycles whenever the bank writes one of its
pools, on the bank's own state, and logs how long each token's cycle keeps
paying (`age_slots`). It starts evidence-only.

Open questions, each with what would settle it:

- **Do persistent mispricings occur on the watched set often enough?**
  Settled by `scan opportunity` events with `age_slots` > 0 per hour, each
  checked against the blocks for whether someone else took it first.
  First evidence (2026-12-11, two hours, evidence-only, a watch set of a
  few dozen long-tail WSOL tokens): 46,875 pool writes re-priced, 20
  cycles cleared the floor, none persisted to the next scan, and the
  largest were traded by others in the next slot with priority fees far
  above a share-of-surplus bid. On that set, no; the open question moves
  to the venues and paths it doesn't cover (prop AMMs, four or more pools,
  tokenized assets).
- **How far to search.** Cycles of 4 to 5 pools need a graph search in
  log-price space, then exact re-pricing of the candidates, within a slot.
  Settled by the share of found profit that needs more than three pools.
- **Prop AMMs as venues.** Their quotes come from oracle or quote accounts
  rather than reserves; a conservative quote with a minimum output may be
  enough to trade the lagging quotes. Settled by quote parity against
  their swaps on mainnet.
- **Size.** The largest mispricings repay large inputs only when depth
  allows. Flash loans (lending protocols' same-transaction loans) could
  supply size without held inventory, at the cost of accounts, compute and
  a fee; settled by fitting a loan, a 3-pool cycle and the repay in one
  transaction under the size and compute limits.
- **Bid.** A share of surplus never overpays a small trade but underpays a
  large one; a bid that rises with expected profit (with a cap per trade)
  is needed for the large tail. Settled by landing rates by bid.

### 2026-12-11: every refusal and revert of a live scan, explained

A live pool strategy with the reactive desk and the scan both sending
ran from 11:37 to 13:22 UTC on 2026-12-11 (input at most 0.1 SOL, bid 5%
of surplus up to 100,000 lamports, blockhash `expires_within: 2`, one
unresolved transaction per wallet). Every refusal, not-sent and revert
in the runtime log and execution records was traced.

**Refusals and failures by layer:**

| Layer | Count | Message | Cause | Verdict |
| --- | --- | --- | --- | --- |
| Reactive desk | all | (silent: no `reactive desk minute` since a bridge was configured) | A pending swap on a token's bridged pool reached `decide` with no leg and tripped `assert!(.., "a trigger has a swap")`; the panic ended the desk's task and the scan kept running | **Bug**, fixed: bridged pools' swaps are legs, an empty leg set is refused |
| Scan | 457,028 | `dropped` (scan desk minute) | The scan rewrote its pool set every pass, contending the lock the validator thread's `try_read` takes for each account write | **Bug**, fixed: rewritten only when the watch list changes |
| Scan | 63,745 | `no cycle` | No profitable cycle through the written pool; best 0.01 SOL margin −110 bp at the median minute | Correct |
| Scan | 689 | under the floor | Positive but under the profit floor | Correct |
| Scan, not sent | 12 | `the transaction is N bytes, past 1232: the route needs an address lookup table` | Three-pool cycles of 1,397–1,537 bytes, and no lookup table configured | Correct; needs a lookup table (an on-chain action) |
| Scan, not sent | 3 | `risk admission: setup wallet has another unresolved transaction` | One unresolved transaction per wallet | Correct; policy (`wallet_pending_max`) |
| Scan, not sent | 3 | `the per-minute bound` | `sends_per_minute_max` 4 | Correct |
| Strategy step | 721 | `its pools couldn't be read: setup wallet has another unresolved transaction` | The component's step skips its pool read while a send is unresolved | Correct with one in flight |
| Strategy step | 64 | `quote snapshot is older than its step's trigger` | The component refuses a stale quote | Correct |
| Strategy step | 94 | `a step is skipped: the one before still runs` | Overlapping steps | Correct |
| On chain | 7 | Meteora DLMM 6003 `ExceededAmountSlippageTolerance` | The pool moved before the send landed | Lost race / transient state |
| On chain | 5 | PumpSwap 6004 `ExceededSlippage` (needed 0.04–0.20% more input) | Same | Lost race / transient state |
| On chain | 4 | Orca 6038 `TickArraySequenceInvalidIndex`, uncatalogued | The pool moved an array in the swap's direction before it ran; the swap carried only the quote's three arrays | **Bug**, fixed: catalogued, and the next array rides as a supplemental tick array |
| On chain | 1 | Orca 6037 `AmountInAboveMaximum` | The pool moved | Lost race |
| Expired | 6 | released by the expiry watch, no fee | Not included within two blocks; five of six had BAM leaders in reach, bids of 260–28,000 lamports | Correct (the lifetime working); policy: bid and ingress |

**Every revert, against its block.** For each of the 16 on-chain
reverts, the blocks from the decision's slot to the landing slot were
read and every transaction writing the route's pool accounts before ours
was listed:

- **Same-slot landings (8):** we landed at positions 127–331 of the
  decision's own block, behind 3–64 successful writers of the same pools
  (e.g. `s55Xvpk…` at 331 of 524 behind 64; `42PKS19…` at 163 of 225
  behind 19). The scan priced a mid-block state that later transactions
  in that block had already moved.
- **One-slot-late landings (8):** in the landing slot, 0–4 writers came
  before us (`2f5VrJz…` had none and still failed, because a writer at
  position 18 of the decision's slot moved the pool after the state we
  read).
- Every scan send had `age_slots` 0: none of the 22 cycles sent had been
  seen in an earlier slot. Of the 40 cycles that cleared the floor, 3
  persisted a slot.

**Conclusion.** Most reverts are a scan acting on a block's intermediate
state, not a pricing error: no quote mismatch was found. Hence
`send_after_slots` (sends only cycles that survived a slot). The
remaining work is policy: lookup tables for three-pool routes, more than
one unresolved transaction per wallet, and a bid that wins inclusion
behind BAM leaders.

### 2026-12-11: what a bid buys behind BAM leaders, and lookup tables

Five of six reactive or scan sends that expired without landing on
2026-12-11 had BAM leaders, with bids of 260–28,000 lamports. A BAM
validator's gossip TPU is its BAM node (RFD 0002), so a QUIC send to the
leader's advertised TPU does reach the node that sequences its block; it
isn't dropped. BAM ranks by reward per compute unit (tips plus priority
fees, [bam.dev DBI](https://bam.dev/docs/bam/dbi/)), and each cycle asked
for each kit's worst-case compute: an Orca leg alone requested the whole
1,400,000-unit ceiling. A 28,000-lamport bid over 1.4M requested units is
0.02 lamports a unit, ranked behind anything bidding for what it uses.

Changes:

- **Round-trip compute budgets** (`Program::round_trip_compute_unit_limit`):
  each leg requests the 99th percentile of mainnet arbitrage transactions
  through its venue, measured over 200,000 successful multi-swap
  transactions (Orca 200k, Raydium CLMM 250k, PumpSwap 100k, DLMM 150k,
  DAMM v2 100k), plus the 40k overhead. An Orca and DLMM cycle asks for
  390k instead of 1.4M, so the same bid ranks about 3.6 times higher.
- **A progressive bid** (`reactive.bid_curve`): the surplus above a
  threshold is bid at a steeper share. Winners of contested cycles paid
  17–34M lamports in priority fees; a flat 5% capped at 100,000 can't
  compete for large ones, while a steeper share on small ones loses money
  (RFD 0013's evidence on a studied bot that bid 61–66% on small trades).
- **Address lookup tables:** three-pool routes of 1,397–1,537 bytes were
  refused before sending. `mtx lookup-table create|extend` makes a table
  owned by the wallet, bounded by its own cost limit.

Still open: whether BAM nodes give plain QUIC sends the same treatment as
Direct Bundle Ingest submissions at equal reward per unit, and whether a
leg exceeding its budget fails on compute often enough to matter (each
such failure is a cheap revert counted in failure costs).

### 2026-12-11: who wrote a send's accounts, and prop-AMM probes

Two evidence tools went live (mtx `67a28817`, `823595dd`, `2beea060`,
`e92a6ff5`):

- **Rivals.** Every TPU send now records the successful transactions that
  wrote its writable accounts between its decision slot and its own
  execution, from the host's transaction notifications (index in block,
  fee, Jito tip, priority per consumed unit, the signer's SOL change). A
  reverted or expired send's delivery evidence names who moved its pools
  first, without reading blocks afterwards.
- **Prop-AMM probe.** Prop AMMs have no public curve, so only their
  programs quote them. `reactive.prop_probe` simulates each probed token's
  two-leg cycle (prop AMM one way, curve AMM the other) at the node's bank,
  both ways, and logs the settlement account's change. First evidence,
  0.05 SOL cycles through SOL/USDC between 19:32 and 19:47 UTC: 17 cycles,
  none profitable; BisonFi against Orca or DLMM came out at −1 to −4 bp,
  one HumidiFi cycle at −102 bp. Prop AMMs had no direct route to the
  memecoins the desk watched. Tokenized equities trade against USDC there,
  so a SOL-settled probe can't reach them directly.

### 2026-12-19: the shred reader's lookup tables, and where reaction time goes

The shred reader discarded a v0 transaction's address table lookups and
sent its static keys only. The runtime refused every such datagram ("an
index past the keys", about 40 a second on a mainnet node), so a trigger
that loaded its pool from a table reached the desk only through the
validator's notification, once its whole data set had arrived. The tap now
resolves lookups from a cached copy of each table (mtx `723469b4`): 1 to 2
µs a transaction (p50 and p90), about 150 tables held, and no refusals
since.

Measured on the node, 1,199 decisions before and the first after:

| From the trigger slot's first shred | Before (p50 / p90) | After (p50 / p90) |
| --- | --- | --- |
| Trigger in the desk's ring | 150 / 252 ms | 103 / 349 ms (5, all `shred_reader`) |
| Decision built | 152 / 254 ms | 106 / 350 ms |

The desk's own hops are short: ring to wake 10 µs p50 (31 p90), reading
pool states 403 µs (957), the search 16 µs (1.4 ms), building 217 µs
(252), signing and sending 236 µs (274). The tap's arrival-to-sent work
is 89 µs p50 and 708 µs p90. A Unix datagram between two threads on the
node, paced like the feed, takes 5.7 µs p50, 9.0 µs p90 and 17 µs p99.

What we learned:

- **`received_us` isn't the feed's delay.** It counts from the slot's first
  shred, and a trigger is produced partway through its leader's slot. The
  slot's first watched deshred (`first_deshred_us`, 34 ms p50) is any
  watched transaction's, not the trigger's. The delay that matters runs
  from the trigger's own shreds to the send: about 1 to 2 ms, most of it
  the tap's search, the pool reads and signing.
- **The socket isn't worth replacing yet.** A shared-memory ring would save
  at most about 5 to 15 µs of that. Reading pool states (0.4 to 1 ms) and
  the tap's search at p90 (0.7 ms) are larger.
- **Still open:** stamping each trigger with its shreds' arrival time in
  the tap, so the timeline measures shreds to send directly; and comparing
  the predicted pool state with the replayed one for each decision.

### 2026-12-20: the reader's and the search's stages

With every trigger timed stage by stage (ADR 0003), the two slowest stages
of a shred-reader trigger before reaching the desk's sign were the tap's own
work and the route search. Measured on the node, 2026-12-20, refused
triggers timed too since 04:11 UTC:

| Stage | Before | After |
| --- | --- | --- |
| Tap, per packet that sent (p50 / p90 µs) | 73.5 / 650 (28 one-minute windows, 209,629 packets) | 35 / 315 (4 windows, 23,863 packets) |
| Tap, trigger's receipt to send at the desk (p50 / p90 / p99 µs) | 167 / 277 / 277 (5 decided triggers) | 152 / 222 / 297 (4,096 triggers) |
| Search (p50 / p90 / p99 µs) | 136 / 143 / 145 (decided triggers only) | 6 / 11 / 20 (4,096 triggers, refused included) |
| Quotes per search (p50 / p90 / p99) | 164 / 244 / 244 (12 decided triggers) | 2 / 2 / 6 (every trigger); 87 (3 decided triggers) |

The before and after search figures cover different triggers: before, only
decided ones were timed; now most triggers are refused after a two-quote
edge probe. The decided sample since is too small to compare. A fixture
benchmark (`cycle::tests::sizing_cost`, PumpSwap) isolates the change: a
route sized to the atom takes 5.3 µs and 82 quotes, to 0.1 bp 3.8 µs and
54; a route without edge, 5.5 µs sized and 0.1 µs probed.

What we learned:

- **The signature check doesn't need to precede the send.** Sent as a
  candidate, the check (34 µs p50, 37 p90 on its own thread) runs while the
  desk reads and searches; the desk's verdict stage is 1 µs. About 0.8% of
  candidates are forged (misread bytes), all refused before signing.
- **Rebuilt shreds dominate the tap.** 77% of sends are found in shreds
  rebuilt from parity: 177 µs p50 from receipt live, against 23 µs for a
  shred as it came. Searching a rebuilt batch once and decoding afterwards
  cut it offline (a 306,449-packet replay: 120 to 101 µs p50, 184 to 126
  p90) and the replay's whole time from 1.61 to 0.95 s. Live gains are
  smaller (p90 266 to 241 µs) and noisy across minutes.
- **Gating Reed-Solomon recovery would lose most sends**, for the same
  reason: it can't be skipped for batches without a watched key without
  rebuilding them first.
- **AVX2 signature checks were already on.** curve25519-dalek 4 picks its
  AVX2 backend at run time on stable; nothing to change.
- **Still open:** pinning the tap's capture and checks to cores of their
  own (`serve --core`, `--verify-core`) needs the service's arguments
  changed by the host's operator; the process can't be re-pinned from
  outside. The desk's read stage (38 µs p50 but 404 p90) is a fallback
  from the hot assembly in about half the decisions (35 / 53 µs hot,
  355 / 616 fallback, 53 decisions).

### 2026-12-20: why the desk's reads fell back, and the read stage after

Counting each decision's read by why it missed the cache (ADR 0003, the
hot assembly) on a mainnet node:

| 14:01–14:13 UTC, 40,751 decisions | Count |
| --- | --- |
| From the cache at once | 21,277 (52%) |
| Pool written in the replaying slot | 10,444 |
| Clock written in the replaying slot (DLMM pools need it) | 7,493 |
| A Meteora DAMM v2 pool (fails on the node's path too) | 1,301 |
| A pool unwatched by another holder | 211 |

Serving an account as it stood at the processed slot, from its last write
of an earlier slot, and keeping an account watched while any holder needs
it:

| | Before (14:01–14:13) | After (14:20–14:36) |
| --- | --- | --- |
| Pools from the cache | 52% of 40,751 | 96.5% of 53,710 |
| Read through, DAMM v2 aside | 45% | 0.5% (new tick or bin arrays, mints, extensions not yet read) |
| Read stage, p50 / p90 / p99, every trigger | 61 / 488 / 922 µs (4,096) | 36 / 76 / 281 µs (4,096) |
| Ring to sent, decided triggers | 700 / 1,110 / 1,159 µs (14) | 522 µs (3) |

The wallet's accounts came from the cache in 99.7% of 107,420 reads; the
rest were token accounts of tokens never held, read once each.

What we learned:

- **The cache was answering a slot behind itself.** Its processed state
  was overwritten by the replaying slot's writes for every busy account;
  keeping one earlier write each makes the processed state servable.
- **The decided-trigger sample is small** while Zoom stays at its caps;
  the per-trigger read stage, refused triggers included, is the
  meaningful comparison.
- **Still open:** Meteora DAMM v2 pools assemble on neither path (3% of
  decisions refused); a tick or bin array the price newly reaches is read
  through once, and could be watched ahead of it.

### 2026-12-20: where build, sign and send go, live

Each decided trigger's build is now timed by part (`spans_us`), and every
risk admission, admitted or refused. Over 17 to 19 sends on a mainnet node
(15:13–15:40 UTC), in µs, p50 / p90:

| Part | Time |
| --- | --- |
| Exact plan of the chosen size | 58 / 64 |
| Instructions and plan, size checked | 42 / 58 |
| Delivery route and tip | 11 / 13 |
| Tip market, policy check, the send's start | 5 together |
| Risk book legs | 5 / 5 |
| Blockhash and the signed message's compile | 43 / 47 |
| Signing | 27 / 28 |
| Risk admission | 468 / 1,279 |
| The transport's first attempt, until its answer | 5,208 / 26,153 |

Compiling a plan once instead of up to seven times (mtx `3f788198`) took
a fixture's build from 12.0 to 7.5 µs and its signature path from 21.3 to
15.0 µs. Live, the stages moved from Build 86 / 106, Sign 94 / 98 µs
(6 sends, all refused at admission) to 105 / 126 and 74 / 84 µs (9
sends); routes differ between the samples.

What we learned:

- **Before the cap moved, the live send stage was a refusal.** Every send
  was refused by the risk budget at admission, about 165 µs. With sends
  admitted, the stage is the transport's first attempt: 7 of 19 accepted
  by the TPU, 7 by a Jito bundle, and Harmonic's bundle refused 5 (four
  rate-limited, one tip refused).
- **Admission is the largest part a send controls**, 0.5 to 1.3 ms. Moving
  it off the hot path (a budget reserved ahead for the next sends) keeps
  its guarantees only if the reservation is released exactly as a refused
  one is; that needs the owner's decision before any change.
- **The desk waits for the transport's first answer**, 5 to 26 ms, though
  the transaction left at the attempt's start. Returning at dispatch would
  free the desk for the next trigger, but the risk book records delivery
  from that answer; also an owner decision.
- **Building and signing are about 0.2 ms together.** Per-route templates
  (accounts, tables and budget fixed, amounts and blockhash patched) would
  save most of the instructions' 42 µs and the compile's; the exact plan's
  58 µs is the exact quote the minimum-out rests on.

### 2026-12-20: unmodelled instructions and passed slots

Counting the desk's refusals for an unmodelled instruction by discriminator:
`collect_fees_v2` (62 in 5 minutes) and then, once it was ignored,
`reset_position_range` (87 in 15 minutes) can't move a Whirlpool's quote
and are now ignored; `reposition_liquidity_v2` and PumpSwap's
`sweep_creator_fee` stay refused (ADR 0003).

The per-slot bound's "over budget" was nearly all triggers from a slot
the desk had passed: 2,359 in 15 minutes, none over the cap, 87% from the
shred reader. 2,055 were from the slot just before in the same leader's
window; 900 of those were decided to measure them, and none had a cycle
that paid. They stay turned away.

### 2026-12-20: admission, dispatch and the desk's wakes

Admission's parts on a mainnet node (µs, p50 / p90, cumulative): validation
(which checks the transaction's signature) 61 / 66, the cached evidence and
the authority lock 62 / 67, the fee 64 / 69, the reservation done 519 / 668
before the in-place log (6 sends), 263 / 297 after (38 sends). Of a
reservation's ~200 µs, its checks (the wallet's lease, pending and budget
checks) take about 70 to 90 and its journal event, written and applied,
about 115; the synced write itself about 20.

Returning a send at dispatch freed the desk: from the decision to the
send's return, 906 / 21,549 µs (4 sends) became 464 / 506 (23 sends); the
send stage 13,751 / 24,116 (9) became 323 / 356 (26), and from the kernel's
arrival of the trigger's shred to the send's dispatch 14,414 / 27,035 (9)
became 851 / 1,724 (26). No dispatched send failed or waited inline, and the
risk book held no unresolved reservation afterwards.

The wake stage's p90 (34 to 46 µs, from 13 just after pinning) is time in
the ring behind the desk's own work on triggers before it: over six minutes,
a trigger finding the desk parked waited 8 to 9 µs at the median and 13 to 15
at p90, one finding it awake 2 to 3 and 8 to 18, the desk's bookkeeping
between waking and reading the ring 1 / 3 µs. Two thousand watched swaps a
minute, each decided in about 0.1 to 0.3 ms, queue behind one another.

### 2026-12-20: the remaining list, measured

On a mainnet node (UTC, µs p50 / p90, sample sizes in brackets):

- **Admission's checks** took 70 to 90 µs counting a wallet's unresolved
  sends by scanning every record; from the wallet's ledger, 6 / 8 [25].
  The whole reservation 263 / 297 [38] became 198 / 228 [25]; its synced
  in-place write is still about 90 µs on the validator's busy disk.
- **Checkpoints** now run off the send path: 15.4 and 14.4 ms of snapshot
  writing outside the lock, where one had stalled a send 15.9 ms.
- **Newest-first decisions** superseded 1,588 triggers in 37 minutes (43 a
  minute). The wake stage moved from 9 / 34 to 8 / 38 [4,096]: a parked
  desk's wake is 8 / 14 with a p99 of 0.6 to 0.8 ms (its thread's own wake),
  an awake one's 2 to 3 / 9 to 10.
- **Shared plan states and the precompiled message**: Build 105, Sign 94
  [3]; too few sends since to compare. Signing itself is 27 µs, choosing
  the blockhash 4 / 5.
- **Read-ahead** read 198 accounts in its first minute; the remaining
  read-throughs (0.5%) were mostly adoptions evicted from a full set of
  4,096, which is now three quarters of the watch set.

### 2026-12-21: the reader's rebuilt path and the last refusals

Rebuilding a batch shred by shred, and finding keys once per shred:
replaying the 306,449-packet capture sends the same 20,886 verified
transactions, a rebuilt shred's early ones 77 to 80 / 115 to 127 µs from
receipt (p50 / p90) where they were 98 to 100 / 126 to 128. Live, over
15,000 to 24,000 each minute: 116 to 120 / 147 to 151 µs became 95 to 97 /
140 to 144; the desk's reader stage 105 / 140 / 185 became 77 / 135 / 173
(4,096 triggers), and shreds to the transaction leaving 764 / 1,102 /
1,963 µs (117 sends). Batching a batch's sends into one call wasn't built:
with shreds searched as they are rebuilt, each send goes as soon as it is
found, and the send part is 5 / 30 µs a packet.

Modelling a trigger's Whirlpool position changes took the reposition
refusals (about 12 a minute) to none in 15 minutes; captured pool states
showed a PumpSwap creator-fee sweep moves neither reserve its curve reads,
and it is now ignored (it was about 4 a minute).

