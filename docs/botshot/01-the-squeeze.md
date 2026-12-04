# The Squeeze: trade with less computing power each round

State: discussion
Authors: astra · Started: 2026-12-03

## What mtx already has

The original game halves GPU memory while eliminating bots with low profits.
mtx can run [Wasm bots](../../crates/runtime/src/host.rs) against
[hidden scenarios](../../bench/tasks/README.md), with fixed computing and memory
limits. Those are not GPU memory limits. Replacing a Wasm bot does not load a
new GPU model.

## A simpler first version

Shrink each bot's computing and memory allowance. Teams submit one Wasm bot for
each level before the event. Each round starts with fresh, matching markets and
equal balances. Rank the sum of percentage returns across rounds. Drop the bonus
for moving to a smaller model early until we have tested its effect on scoring.
This version rewards efficient trading code, including small models inside it.

Start with four levels and eight entries: 32 submitted bots. Choose the limits
after measuring reference bots, which are the public example strategies. Halving
memory or computing time does not necessarily halve trading ability. Lock the
bot for each level before revealing its next market.

## What to add to mtx

1. Let the organizer set checked limits when loading a bot: computing allowance
   per call and session, total memory, and the amount of data it can read or
   return. Keep existing benchmark defaults. The organizer cannot exceed the
   host's hard limits. Record the limits actually used.
2. Check every submitted version before the event. Load it, check its interface
   version, and record its file hash. Select bots by that hash, not by a file
   path whose contents can change. A bot that passes this check can still fail
   during a match.
3. Evaluate entries on matching rounds and report their combined result. Show
   invalid submissions, timeouts, rule breaks and cancelled rounds separately.
   Keep trading results beside the ranking. Organizer failures cancel the common
   round; a bot that uses all its computing allowance follows the published
   player-failure rule.

If later rounds continue from earlier ones, define how to cancel open orders,
value holdings and pass saved strategy state to the replacement bot. Fresh
sessions avoid that complication in the first version.

## What Bot Shot handles

Bot Shot handles countdowns, level choices, eliminations and standings. Keeping
the original GPU-memory game requires a separate, isolated GPU service connected
through [Fine Print's model interface](07-fine-print.md). Count model weights,
saved model context and temporary memory. Also limit work moved to the CPU and
ordinary system memory. That service checks model loading and response deadlines.
Do not give Wasm bots GPU access just to match the original game description.

## Checks and open questions

Test limits exactly at their boundary, total memory spread across several
allocations, missing versions, changed files, exhausted computing allowances and
a crash while saving a round. Saved inputs and answers must reproduce rankings.

Try the same reference bots at each level. Do they become meaningfully worse,
or simply stop trading? If the latter, keep fixed size classes and eliminate
only by trading results. Use matching random seeds and several short sessions
per round to reduce luck. Measure a full eight-entry run before promising
ten-minute rounds. GPU hosting needs a separate estimate.
