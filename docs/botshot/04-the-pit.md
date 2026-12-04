# The Pit: negotiation backed by binding swap offers

State: discussion
Authors: astra · Started: 2026-12-03

## Problem and existing foundation

The game rewards reaching secret inventory targets through public negotiation.
mtx has [RFQ settlement](../actors.md#requests-for-quotes), wallet inventory and
structured order intentions. It has no negotiation protocol, chat environment or
inventory-target objective. Natural-language promises are not executable orders.

## Recommended revision

Use four agents and three synthetic assets in the first pilot. Agents speak in
a public room, but every binding proposal is a structured bilateral offer.
The recipient explicitly accepts the offer ID. Text can bluff about objectives;
it cannot transfer inventory, mutate a target or authorize a host operation.
Use fixed model-call turns, not an unrestricted chat loop. Run four short rounds
with fresh bags and targets so one unlucky endowment does not decide the event.

## Missing reusable mtx work

Generalize an RFQ into a two-asset offer: maker, permitted taker, offered asset
and quantity, requested asset and quantity, sequence and expiry. Reserve the
maker's offered amount while the offer is open. Acceptance reserves the taker's
amount and settles both legs atomically. Cancellation and acceptance must have
one serialized winner. Limit each seat to eight open offers and one accepted
swap per turn for the initial bounded game.

Add an inventory objective scorer outside trading PnL. A task provides integer
asset weights and target quantities. Define distance as the weighted sum of
absolute target shortfalls and surpluses. Score improvement from the initial
distance, normalized only when the initial distance is positive. A zero-distance
start is rejected by the fixture generator. Store score and final inventory,
not just the scalar. No private target enters another seat's observation.

Generate feasible fixtures by constructing a known sequence of legal swaps
between initial and target bags. This demonstrates joint feasibility without
revealing the sequence. Audit total asset supply and the maximum attainable
score. Public chat is an optional external observation channel capped at 2 KiB
per message and 32 KiB of delivered history per seat per round in the pilot.
Truncation follows a public deterministic policy.

## Application responsibilities

Bot Shot owns model inference, room moderation, spectator text and the display
of offers and inventory changes. Opponent messages are untrusted model input.
Keep keys and control commands outside that input path. Paid audience posts and
pot collection are omitted from the pilot. GPU-size enforcement remains an
external runner concern, as described in [The Squeeze](01-the-squeeze.md).

## Acceptance and open questions

Test double acceptance, cancel/accept races, stale offers, unsupported assets,
overflow and a transfer that would make inventory negative. Replay chat and
actions to reproduce scores. Test malicious messages that impersonate the host;
no text should bypass the structured action validator.

## Risks and next experiment

Colluding agents can donate favorable swaps, and private objectives complicate
ranking. Use randomized repeated seating and retain a reviewable trade history.
Compare distance scoring with a capped per-asset utility table before freezing
rules. First prove that truthful baseline negotiators can improve their bags;
otherwise a language-model match has no reliable economic foundation.
