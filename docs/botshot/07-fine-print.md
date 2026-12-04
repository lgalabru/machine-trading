# Fine Print: short prompts driving identical trading tools

State: discussion
Authors: astra · Started: 2026-12-03

## Problem and existing foundation

Every entry supplies a short prompt to the same hosted model. mtx supplies
[market observations and order execution](../../crates/runtime/src/desk.rs),
mandates, isolated scenarios and reports. The Wasm host cannot call a remote
model. the pending RFD 0012 strategy-design proposal concerns
strategy design and must not be mistaken for a live inference service.

## Recommended revision

Use independent copies of matched scenarios for the first event. Freeze prompts
before each of three heats, resetting capital between heats. Each prompt runs
on three scenario seeds with the same model configuration. Rank average net
return, with mandate breaches handled by an explicit published disqualification
rule. Report dispersion. Three replicas are a pilot budget, not a guarantee
that model-call noise is negligible.

Cap user prompts at 1,024 UTF-8 bytes, checked before submission. The fixed host
instructions, tool schema and market context do not count toward that entry cap
but are identical and published. A byte cap is not a token cap. No on-chain
transaction-size assumption is needed. Copying prompts is legal and can yield
similar results in independent arenas; remove the claim that copies necessarily
split fills in this version.

## Missing reusable mtx work

Add an external decision adapter at the host boundary. An observation includes
session/turn IDs, market state, allowed actions, mandate room and history within
fixed limits. A response contains a bounded structured action sheet. Validate
it through the existing planner, venue checks and execution path. Do not accept
arbitrary generated code or let a model response change its own mandate.

Each response binds the observation digest, seat, sequence and deadline from the
[shared contract](README.md#shared-proposed-contracts). Unknown fields, invalid
numbers and unsupported actions produce a typed rejection. The pilot allows
one model call and at most eight actions per turn, with a 2,048-token output
ceiling and a five-second response deadline. Rehearse those limits before
freezing them. Late or malformed output is a no-op; it does not receive a hidden
repair call or a replacement sample.

Journal exact model inputs, accepted outputs, refusals, model identity and usage.
Replay outputs to reproduce trading, not inference. Reset conversation state
between replicas. A host outage pauses or voids the common heat; an individual
entry's invalid output remains its result. Add an authorized spectator projection
of observations, trades and scores with reconnect snapshots.

## Application responsibilities and shared-market extension

Bot Shot owns prompt entry and revisions, model hosting, equal scheduling,
registration and presentation. GPU workers never hold trading keys. Crowd
rewrites can wait until the basic prompt contest is validated.

For the original price-impact copying rule, build a multi-seat simulation loop:
one pre-turn market snapshot, bounded collection barrier, precommitted rotating
execution priority, per-seat portfolios and self-trade handling. Multiple
independent sessions do not implement it. Match results must disclose that
priority affects fills even though inputs are synchronized.

## Acceptance and next experiment

Test stale/duplicate responses, prompt byte boundaries, malformed output,
provider timeout, replica context leakage and journal restart. Compare no-op,
fixed-rule and several short-prompt baselines on paired scenarios. Measure full
turn latency and inference utilization with eight entries and three replicas.
Only promise a live heat duration after that capacity test.
