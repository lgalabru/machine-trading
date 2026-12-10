# RFD 0008: Same-slot reactive execution

State: discussion · adopted in ADR 0003: token pairs, priority delivery, run end, predicted-state sends, pool discovery, two-pool reactive cycles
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
return, to the current leaders. Still open: three-hop cycles, cycles that
open on DLMM (no exact-output quote), bundles on this path, tokens with
transfer fees (the cycle must hold its exact amount whole), and the
post-hoc capture of who took each cycle inside mtx.

## Open questions

- **How does the leader place a follower directly behind the trigger?**
  Candidates: the follower reaches the leader's scheduler within the same
  batch and sorts behind it on priority within a write-locked account
  chain; a block engine bundles them; or order flow is private. Evidence:
  send a predicted-state candidate to the current leader's TPU with known
  timing and fee, and record its position relative to the trigger across
  Jito, Harmonic, BAM and native leaders (block positions come free with
  the full-history reads). Measure send latency against the leader's
  remaining slot time.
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
  fees, Token-2022 extensions). The first profile accepts classic SPL
  tokens only.
- Same-slot sending competes on latency the node may not have; the
  measurement above decides whether the path is worth more work.

## What we learned

- 2026-12-10: on Orca Whirlpool and Raydium CLMM alone, the leading
  wallet's largest WSOL-settled pair was SOL/USDC (4,412 trades, 82 SOL
  net in about 100 days, 1,770 trades in the last ten). Its next largest
  CLMM-only tokens made 6–16 SOL each. Most of its profit is elsewhere,
  on venues mtx doesn't yet execute.
