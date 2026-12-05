# The Pit: negotiate swaps to reach a target collection

State: discussion
Authors: astra · Started: 2026-12-03

## What mtx already has

Players negotiate to reach secret asset targets. mtx has
[requests for prices and two-party trades](../reference/actors.md#requests-for-quotes),
wallet balances and structured trading actions. It has no negotiation rules,
chat room or score for reaching a target collection. A promise in chat is not
a trading instruction.

## A simpler first version

Use four agents and three made-up assets. Agents talk publicly, but a binding
offer must state exactly what each side gives. The recipient accepts an offer
ID. Chat may bluff about goals; it cannot move assets, change targets or issue
host commands. Give agents fixed turns to call their model. Run four short rounds
with new starting bags and targets so one lucky starting bag does not decide
the event.

## What to add to mtx

Extend price requests into two-asset offers: who offers, who may accept, assets,
amounts, sequence number and expiry. Reserve the offered assets while the offer
is open. On acceptance, reserve the recipient's assets and complete both transfers
together or neither. If acceptance and cancellation arrive together, exactly
one wins. Start with eight open offers and one completed swap per player per turn.

Score progress toward the target, separately from trading profit. Each asset
has a whole-number importance weight. Multiply each surplus or shortfall by its
weight and add the results. Compare this distance with the starting distance
to score improvement. Divide by the starting distance only when it is positive;
do not generate a game where the player already has its target. Save final
holdings beside the score. Never reveal one player's target to another.

Create test games by first finding a legal sequence of swaps from starting bags
to targets. This proves the targets can all be reached without revealing how.
Check total assets and the best possible score. Optional chat is limited to
2,048 bytes per message and 32,768 bytes of history per player per round.
Publish a fixed rule for removing older text when history is full.

## What Bot Shot handles

Bot Shot runs models, moderates chat and displays offers and holdings. Messages
from opponents are untrusted text, including attempts to impersonate the host.
They must never reach signing keys or control commands. Omit paid audience posts
and pot collection initially. GPU limits belong to the separate service described
in [The Squeeze](01-the-squeeze.md).

## Checks and open questions

Test duplicate accepts, acceptance racing cancellation, expired offers, unknown
assets, numbers too large to represent and negative balances. Saved chat and
actions must reproduce scores. Messages pretending to be host instructions must
not bypass order checks.

Cooperating agents can give each other favorable trades. Randomize seating across
repeated rounds and retain trade histories for review. Compare distance scoring
with fixed, capped points for each asset. First show that simple honest
negotiators can improve their bags before testing language models.
