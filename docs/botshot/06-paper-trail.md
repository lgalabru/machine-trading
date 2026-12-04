# Paper Trail: infer hidden events from a bounded ledger view

State: discussion
Authors: astra · Started: 2026-12-03

## Problem and existing foundation

Models infer private company events from transactions, retaining only a small
case file. mtx's [actors](../actors.md) already produce informed, decoy and noise
flow with seeded identities. Actor rosters can be privileged information for an
anchor bot; they must never leak to ordinary detective entries. There is no
observation-only belief scorer or restart-with-case-file host contract yet.

## Recommended revision

Begin with synthetic participants and three companies, each with four mutually
exclusive event labels including no event. The scenario chooses hidden events
before the round and generates imperfectly informed flow. Models only infer;
they do not trade in the first pilot. A live heat map still supplies the central
spectator experience without requiring 100 humans or a new on-chain account.

Set the case-file limit explicitly to 1,024 bytes. Do not derive it from a
transaction's maximum size: account storage, transaction overhead and writes
are separate constraints. Publish the schema and let an optional external
adapter mirror the file on chain later.

## Missing reusable mtx work

Add an observation-only task mode that emits a bounded ledger slice at each
logical turn and accepts a belief vector plus the next case file. It need not
manufacture trading orders to score a non-trading task. Each worker invocation
starts fresh with immutable weights, current input and the previous accepted
file. CPU/GPU caches, filesystem state and KV state must not carry private
memory between calls. The external runner enforces this for GPU models.

Use integer probability units summing exactly to 10,000 per company. Reject
negative, missing or overfull vectors. Average multiclass Brier loss across
companies and turns, then report `1 - loss / 2`, whose range is zero to one.
Every turn has equal weight. Early correct beliefs therefore contribute for
more turns. On an invalid or missing update retain the previous valid belief;
start from a declared uniform prior. Record an invalid-update counter separately.

Add a temporal RPC view or omit RPC entirely. An ordinary chain endpoint must
not reveal future settlement, privileged actor roles or labels in metadata.
Case-file writes use compare-and-swap against the prior version; duplicates
cannot apply twice. Cap the pilot at 120 observation turns, 64 KiB of ledger
input per turn and one update per seat per turn, with deterministic overflow
handling specified by the task.

## Application responsibilities

Bot Shot owns the heat map, audience roles and any later insider lottery. Keep
insider busting out of the pilot: it creates a second game where beliefs affect
profits and can be coordinated strategically. An original-format expansion
needs authenticated crowd admission, event commitments and role-specific views.

## Acceptance and open questions

Test actor-ID leakage, future-data reads, process restarts, oversized files,
invalid probabilities and repeated writes. A uniform-prior baseline and an
informed anchor must bound a useful task. Randomizing superficial wallet IDs
must not erase all learned skill.

## Risks and next experiment

Synthetic clues can be too easy or unlike human behavior. Hold out actor mixes,
not merely random seeds. Test informed-versus-decoy discrimination before adding
crowd flow. The first experiment should establish predictive value beyond price
history, with future labels inaccessible through every input channel.
