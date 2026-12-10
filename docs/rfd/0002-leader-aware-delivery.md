# RFD 0002: Measure leader-aware delivery without changing execution authority

State: discussion
Authors: MTX maintainers · Started: 2026-12-05

## Problem

A bounded retry path exists, but additional routing or fee choices need
measured landing evidence rather than assumptions about validator behavior.

## Sketch

Compare delivery routes under the same transaction identity, payer policy and
blockhash lifetime. Keep shared admission below every transport. Record route,
slot, fee evidence, final outcome and latency. Keep protocol-specific leader
knowledge outside the generic accounting state machine.

### Route by the leader's client

The leader context already carries each leader's gossip client id. Validator
clients take in transactions in very different ways, so one route for all
leaders is wrong for most of them. Findings from reading each client (below)
suggest a sender policy keyed on the client id:

| Client id (gossip) | Way in | Ordering | Route to use |
| --- | --- | --- | --- |
| Agave (3) | own QUIC TPU, stake-weighted QoS | reward ÷ estimated cost, greedy | direct QUIC, staked identity, tight CU |
| Firedancer (5) / Frankendancer | own QUIC or UDP TPU, no stake weighting | reward ÷ cost treap | direct QUIC, sent early, tight CU and data size |
| Jito (1) | gossip TPU is a relayer; own TPU dropped | bundles first-in-first-out, atomic | bundle with in-transaction tip via block engine |
| Agave BAM (6), FireBAM (12) | gossip TPU is a BAM node; own TPU and block-engine bundles dropped | whatever the BAM node sends | BAM-aware submission, reverting batch |
| Harmonic (9, 10, 11) | gossip TPU is Harmonic's relayer | Harmonic's builder streams the block | via the advertised relayer or builder; Jito-layout tips |

The routes `live::tpu` uses today (QUIC to the leaders' gossip addresses, a
plain transaction to Jito, an RPC hedge) fit only the first two rows.

## Open questions

- Does a new route improve finalized landing under realistic contention?
  Compare paired attempts with declared workloads and bounded retry budgets.
- How stale can leader and fee observations be? Inject stale/missing evidence
  and define refusal behavior before enabling the route.
- Which client behavior is pinned? Link exact upstream revisions in the study.

- Does routing by client id raise landing per leader class? Compare the
  per-class landing rate and slot delay before and after, using delivery
  traces with the leader's client recorded.
- How do BAM nodes and Harmonic's builder order plain transactions against
  bundles? Their code is not public; this needs their documentation or
  measured inclusion position.

## Risks

Transport acknowledgement is not finality. More retries can increase load
without improving landing; rebuilding signed payloads can duplicate exposure.

## What we learned

2026-12-05: [Durable execution](../adr/0003-strategy-lifecycle.md) already requires identical
transaction retry and conservative unresolved accounting. The dated client
studies remain in [research evidence](../../ops/research/NOTES.md). This proposal
does not authorize a new funded route.

2026-12-06: Read the transaction ingress of Agave (67e3306a94), Firedancer
(439e17fb7), Jito-Solana (411c96d44b) and Harmonic's Agave fork, salsa
(07ca7751e8). Facts that bear on a sender:

- **No forwarding.** A stock Agave validator forwards only with
  `--staked-nodes-overrides` and only packets from staked senders. Firedancer
  has no forwarding code. A transaction that misses its leader is lost.
- **Agave.** Unstaked senders share a smaller connection pool, per IP. Over
  the per-peer rate, the server stalls the stream, and tpu-client-next drops
  silently when its worker channel is full. Priority is reward ÷ estimated
  cost, where cost includes the requested CU limit and loaded-account data.
  Leaders buffer from about a slot before their window. Scheduling budget
  ramps over 350 ms of the slot.
- **Firedancer.** No stake weighting. Pack ranks by rewards ÷ cost; an unset
  loaded-accounts-data-size limit adds 16,384 to cost. Transactions are held
  until their blockhash expires; one with a blockhash the leader hasn't
  replayed yet is parked. Production stops about 56 ms before slot end.
- **Jito.** While a relayer or BAM node is advertised, packets to the
  validator's own TPU are dropped. Bundles (at most 5 transactions) are atomic
  and charge nothing when they revert, and they take contended accounts ahead
  of banking. Tips go to 8 tip accounts; a transaction must not reference the
  tip payment program.
- **BAM.** Only batches from the BAM node execute; direct TPU traffic and
  block-engine bundles are not scheduled while it is connected.
- **Harmonic.** The scheduler executes blocks streamed from Harmonic's block
  engine in the builder's order; direct TPU packets only land in a fallback
  block built if none arrives by 75% of the slot. Tips use Jito's layout.

Senders gain from: fresh gossip TPU addresses (never cached IPs), warm
connections to the next leaders, a fanout of 1–2 aimed at the current
leader, a tight CU limit and a loaded-accounts-data-size limit, and no
identical resends (all clients dedup by signature).

2026-12-07: The first step of routing by client is implemented
([ADR 0003](../adr/0003-strategy-lifecycle.md), operator extensions):
`routes.by_ingress` chooses roles per ingress kind, `harmonic_bundle` sends a
one-transaction bundle to a Harmonic block engine, and a priority floor
replaces bidding a percentile of per-slot minimum fees. Still open: BAM's
direct bundle ingest, and the loaded-accounts-data-size limit.

2026-12-07: A tip inside the transaction is implemented for pool round trips
(`pools.bundle`, ADR 0003, opportunity-aware delivery): a tipped
one-transaction bundle to Jito's block engine, sent only when the current or
next leader is classified Jito or BAM, the tip reserved and settled by risk.
Open: whether Jito's block engine delivers bundles to BAM leaders, given the
BAM note above (only BAM batches execute while connected). Counting
`bundle delivery decision` and `a send's landing` lines by ingress settles it;
if BAM leaders never land a bundle, `takes_jito_bundles` should drop BAM.


2026-12-09: Over a day of one mainnet round-trip desk's sends, 6 tipped
one-transaction bundles were admitted and none landed: 4 decided for BAM
leaders and 2 for Jito leaders, with tips from 4,080 to 200,000 lamports.
Every one was accepted by Jito's block engine and then expired. All were sent
without a block-engine access key. BAM's documentation
([Direct Bundle Ingest](https://bam.dev/docs/bam/dbi/)) explains the BAM half:
AgaveBAM and FireBAM nodes do sequence Jito bundles, ranked by reward per
compute unit (tips and priority fees), but the block engine forwards a bundle
to a BAM node only when it comes from a whitelisted block-engine access key,
and BAM's own Direct Bundle Ingest (HTTP with an `x-jito-auth` key, or QUIC
from an allowlisted keypair) is allowlisted too. An unauthenticated sender's
bundle for a BAM leader can't reach it, which fits four for four. Six bundles
don't measure Jito's own landing rate.

So a BAM leader counts as taking Jito bundles only when the runtime holds a
whitelisted key (`tpu.jito_auth_uuid`, sent as `x-jito-auth`;
`Ingress::takes_jito_bundles`, ADR 0003). Without one, the default, a BAM
leader gets no bundle. The same day, 21 candidates were skipped because their
leaders ran Harmonic or a native client. Harmonic's builder takes
`sendBundle` on a public, rate-limited endpoint, with the tip paid as priority
fee rather than a transfer
([searcher docs](https://docs.harmonic.gg/searchers/harmonic-bundles)), so
`pools.bundle.harmonic` sends Harmonic leaders a bundle of that shape. Each
tipped send now logs `bundle tip per compute unit` (`tip_lamports_per_cu` over
the simulated limit), the quantity BAM ranks by.

Open, with what would settle each:

- Whether Harmonic bundles land at a better rate, and the public tier's
  limits: `bundle delivery decision` and `a send's landing` lines by ingress.
- Whether bundles reach BAM leaders with a whitelisted block-engine key, and
  whether BAM's Direct Bundle Ingest lands sooner than the block engine's
  forwarding: needs a key from Jito, then the same lines for BAM leaders. DBI
  itself isn't implemented.
- What tip per compute unit wins a BAM or Jito slot for a round trip of this
  size: `tip_lamports_per_cu` against landed bundles.
