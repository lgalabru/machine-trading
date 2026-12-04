# Pick-Off: spectators trade against quoted liquidity

State: discussion
Authors: astra · Started: 2026-12-03

## Problem and existing foundation

The game needs crowd orders that settle against competing makers. mtx already
has [market-making tasks](../../bench/tasks/market-making-cbrs/README.md), seeded
noise and informed flow, and [bilateral RFQ settlement](../actors.md#requests-for-quotes).
The current RFQ clients are trusted scenario actors. There is no public spectator
order gateway or cross-maker crowd router.

## Recommended revision

Start with independent RFQ desks. A spectator requests a fixed-size buy or sell;
all desks see the same request and quote by one deadline. The spectator accepts
one quote. A first pilot can instead route automatically to the best valid quote
with a seeded tie-break, leaving spectators to choose side and timing.
Use simulated balances and a deterministic noise-client backfill. This avoids
requiring a shared continuous order book in the first version.

Rank maker PnL net of inventory mark-to-market and fees. Report volume separately.
Do not add raw volume to dollars: the original PnL-plus-volume rule needs a
unit-consistent formula and is vulnerable to wash trading. A minimum eligible
volume can be a published qualification rule if playtests demand activity.

## Missing reusable mtx work

Add external RFQ inputs with request ID, participant, instrument, side, integer
quantity and expiry turn. Quotes bind the request, maker, price, quantity and
expiry. Accept reserves both parties' inventory atomically, consumes the quote
once, and settles through a host-owned signer. A participant cannot spend the
same play balance at two desks. Unknown settlement stays reserved until resolved.
Existing bilateral settlement is the implementation starting point, not proof
that concurrent external accepts are already safe.

Add recipient-specific observations for informed spectators. A scheduled signal
has a recipient set, release turn and exact content digest. Public event streams
must exclude the signal until the reveal. Noise clients remain visibly labeled
in post-match reports, so crowd and synthetic volume can be distinguished.

Bound the rehearsal to four makers, 64 spectators, one outstanding request per
spectator and two accepted requests per turn per spectator. These are initial
load-test inputs. Record queue refusals instead of silently delaying orders
past their information window. Define disconnect as no new actions; existing
accepted trades remain binding.

## Application responsibilities

Bot Shot supplies participant identity, play-credit issuance, request UI,
private signal delivery, noise-fill scheduling and standings. mtx receives
synthetic participant IDs and explicit balance grants. Wallet login is optional
for a simulation and does not by itself prevent multiple identities.

## Acceptance and open questions

Test duplicate accepts, expired quotes, insufficient inventory, two simultaneous
accepts, late signals and reconnects. Verify aggregate asset conservation through
fills, fees and refunds. Run all-noise, all-informed and zero-human rounds. Test
whether maker collusion or affiliated spectator flow can buy a ranking advantage.

## Risks and next experiment

Best-price routing may concentrate all flow in one maker. Compare that rule with
spectator selection using a fixed bot-driven crowd. Only add a shared book if
continuous competition produces a better game than the RFQ version.
